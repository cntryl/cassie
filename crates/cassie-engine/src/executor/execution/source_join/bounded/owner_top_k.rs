//! Bounded SQL top-k over the exact indexed owner of a `RowStore` join.

use crate::app::StatementReadControls;
use cassie_storage::adapter::QueryStorageRequest;
use std::mem::size_of;
use std::sync::Arc;

use super::super::super::super::projected_read::{
    finish_projected_top_k, ProjectedReadFinalization,
};
use super::super::super::source_collection::{qualification_scratch, row_qualification_bytes};
use super::super::accounting::combined_row_bytes;
use super::{combine_rows, qualify_row, scan, BatchRow, QueryError, SourceExecutionEnv};
use crate::catalog::{self};
use crate::executor::batch::Batch;
use crate::executor::execution::dispatch::PlanExecutionEnv;
use crate::executor::sort::{EvalInput, StreamingTopK};
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::TransactionIsolation;
use crate::types::DataType;
use cassie_catalog::CollectionSchema;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::add;
use cassie_storage::adapter::{ScalarIndexScanRequest, StatementRowStoreIndex};

#[path = "owner_top_k/shape.rs"]
mod shape;
use shape::{Shape, Side};

const RESERVATION_OWNER_BYTES: usize = size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>();
const STRATEGY: &str = "indexed_owner_top_k";

pub(in crate::executor::execution) fn try_execute_indexed_owner_top_k(
    env: &PlanExecutionEnv<'_>,
    plan: &LogicalPlan,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some(shape) = Shape::select(plan, env.controls.max_result_rows) else {
        return Ok(None);
    };
    let env = &SourceExecutionEnv {
        cassie: env.cassie,
        session: env.session,
        binding_context: env.binding_context,
        user_functions: env.user_functions,
        params: env.params,
        parameter_type_oids: env.parameter_type_oids,
        controls: env.controls,
        columns: None,
    };
    if !ordinary_owner(env, &shape)? {
        return Ok(None);
    }
    let Some((parent, child)) = shape.indexes(env) else {
        return Ok(None);
    };

    let storage = env.controls.storage_request();
    let midge = &env.cassie.midge;
    let Some(parent_read) = midge.statement_row_store_index(
        &parent.index,
        parent.relation_id,
        shape.parent_key,
        &[(shape.parent_key, &DataType::Int)],
        &storage,
    )?
    else {
        return Ok(None);
    };
    let Some(child_read) = midge.statement_row_store_index(
        &child.index,
        child.relation_id,
        shape.order_key,
        &[
            (shape.child_key, &DataType::Int),
            (shape.order_key, &DataType::Text),
        ],
        &storage,
    )?
    else {
        return Ok(None);
    };

    let read = OwnerJoin { env, shape: &shape };
    let parent_probe = read.parent(&parent_read)?;
    let mut top = StreamingTopK::new(
        shape.limit,
        EvalInput {
            order: &plan.order,
            projection: &plan.projection,
            params: env.params,
            search_context: None,
            user_functions: env.user_functions,
            session: env.session,
        },
        env.controls,
    )?;
    let stats = if let Some(parent_row) = &parent_probe.row {
        read.children(&child_read, parent_row, &mut top)?
    } else {
        ChildVisits::default()
    };
    let parent_rows = usize::from(parent_probe.row.is_some());
    drop(parent_probe.row);
    drop(parent_read);
    drop(child_read);
    let Some((ranked, slots)) = top.into_unambiguous_rows(stats.cutoff_has_tie)? else {
        // A complete tie would depend on the ordinary input order. All
        // specialized row owners have been released before the fallback.
        return Ok(None);
    };
    let rows = finish(env, plan, slots, ranked)?;
    env.controls.check_interruption()?;

    let runtime = &env.cassie.runtime;
    runtime.record_read_path_index_seek(shape.parent.name, parent_rows, &parent.index.name);
    if parent_rows != 0 {
        runtime.record_read_path_prefix_scan(shape.child.name, stats.visited, &child.index.name);
    }
    runtime.record_join_execution(
        STRATEGY,
        parent_rows,
        stats.visited,
        stats.matched,
        rows.len(),
        None,
    );
    #[cfg(test)]
    super::owner_top_k_tests::completed(super::owner_top_k_tests::Observation {
        parent_probes: 1,
        parent_fetches: parent_probe.fetched,
        child_visits: stats.visited,
        child_fetches: stats.fetched,
        retained_peak: stats.retained_peak,
        accounted_peak: env.controls.peak_query_memory_bytes(),
    });
    Ok(Some(rows))
}

fn ordinary_owner(env: &SourceExecutionEnv<'_>, shape: &Shape<'_>) -> Result<bool, QueryError> {
    let Some(owner) = env.controls.statement_read() else {
        return Ok(false);
    };
    let Some(database) = catalog::relation_database_name(shape.parent.name) else {
        return Ok(false);
    };
    if catalog::relation_database_name(shape.child.name).as_deref() != Some(&database) {
        return Ok(false);
    }
    if let Some(session) = env.session {
        if session.has_collection_changes(shape.parent.name)
            || session.has_collection_changes(shape.child.name)
            || session.transaction_catalog_overlay().is_some()
            || matches!(
                session.transaction_characteristics().0,
                Some(TransactionIsolation::RepeatableRead | TransactionIsolation::Serializable)
            )
            || session.transaction_storage_overlay()?.lock().has_changes()
        {
            return Ok(false);
        }
    }
    env.controls.check_interruption()?;
    env.cassie.check_storage_recovery_required()?;
    Ok(owner.matches_current_family(&env.cassie.midge, &database)?)
}

struct OwnerJoin<'a> {
    env: &'a SourceExecutionEnv<'a>,
    shape: &'a Shape<'a>,
}

#[derive(Default)]
struct ParentProbe {
    row: Option<BatchRow>,
    #[cfg(test)]
    fetched: usize,
}

#[derive(Default)]
struct ChildVisits {
    visited: usize,
    matched: usize,
    cutoff_has_tie: bool,
    #[cfg(test)]
    fetched: usize,
    #[cfg(test)]
    retained_peak: usize,
}

impl OwnerJoin<'_> {
    fn parent(&self, owner: &StatementRowStoreIndex<'_>) -> Result<ParentProbe, QueryError> {
        let schema = self.schema(&self.shape.parent)?;
        let rows = scan::RowTemplate::whole(schema.0.as_ref());
        let _rows_memory = self
            .env
            .controls
            .reserve_query_memory(rows.shared_bytes()?)?;
        let _prefix_memory = self
            .env
            .controls
            .reserve_query_memory(size_of::<serde_json::Value>())?;
        let request = self.request(Some(1));
        let mut parent = ParentProbe::default();
        self.env.cassie.midge.visit_scalar_index_documents(
            owner.index(),
            &request,
            &self.env.controls.storage_request(),
            |hit| {
                #[cfg(test)]
                {
                    parent.fetched += 1;
                }
                parent.row = self.fetch(
                    owner,
                    &hit.id,
                    &self.shape.parent,
                    &rows,
                    self.shape.parent_key,
                )?;
                Ok::<_, QueryError>(false)
            },
        )?;
        Ok(parent)
    }

    fn children(
        &self,
        owner: &StatementRowStoreIndex<'_>,
        parent: &BatchRow,
        top: &mut StreamingTopK<'_>,
    ) -> Result<ChildVisits, QueryError> {
        let schema = self.schema(&self.shape.child)?;
        let rows = scan::RowTemplate::whole(schema.0.as_ref());
        let _rows_memory = self
            .env
            .controls
            .reserve_query_memory(rows.shared_bytes()?)?;
        let _prefix_memory = self
            .env
            .controls
            .reserve_query_memory(size_of::<serde_json::Value>())?;
        // TEXT follows the SQL semantic comparator and whole joined-row tie,
        // so the native prefix intentionally has no LIMIT or early stop.
        let request = self.request(None);
        let mut stats = ChildVisits::default();
        self.env.cassie.midge.visit_scalar_index_documents(
            owner.index(),
            &request,
            &self.env.controls.storage_request(),
            |hit| {
                stats.visited += 1;
                #[cfg(test)]
                {
                    super::owner_top_k_tests::before_child_fetch();
                    stats.fetched += 1;
                }
                if let Some(child) = self.fetch(
                    owner,
                    &hit.id,
                    &self.shape.child,
                    &rows,
                    self.shape.child_key,
                )? {
                    self.keep_candidate(parent, &child, top, &mut stats.cutoff_has_tie)?;
                    stats.matched += 1;
                    #[cfg(test)]
                    {
                        stats.retained_peak = stats.retained_peak.max(top.len());
                    }
                }
                Ok::<_, QueryError>(true)
            },
        )?;
        Ok(stats)
    }

    fn request(&self, limit: Option<usize>) -> ScalarIndexScanRequest {
        ScalarIndexScanRequest {
            equality_prefix: vec![serde_json::Value::from(self.shape.value)],
            limit,
            ..ScalarIndexScanRequest::default()
        }
    }

    fn schema(
        &self,
        side: &Side<'_>,
    ) -> Result<(Option<CollectionSchema>, Option<QueryMemoryReservation>), QueryError> {
        Ok(self
            .env
            .cassie
            .catalog
            .clone_schema_with_controls(side.name, self.env.controls)?)
    }

    fn fetch(
        &self,
        owner: &StatementRowStoreIndex<'_>,
        id: &str,
        side: &Side<'_>,
        rows: &scan::RowTemplate,
        key: &str,
    ) -> Result<Option<BatchRow>, QueryError> {
        let Some(document) = owner.read_document(id, &self.env.controls.storage_request())? else {
            return Ok(None);
        };
        let (_document_memory, document) = {
            let (document, memory) = document.into_parts();
            (memory, document)
        };
        if document
            .payload
            .get(key)
            .and_then(serde_json::Value::as_i64)
            != Some(i64::from(self.shape.value))
        {
            return Ok(None);
        }
        let (mut memory, row) = scan::own_document(&document, rows, self.env.controls)?;
        memory.try_grow(add(
            row_qualification_bytes(&side.qualifier, &row)?,
            RESERVATION_OWNER_BYTES,
        )?)?;
        let _qualifier_scratch = qualification_scratch(self.env, &side.qualifier)?;
        let row = qualify_row(row, &side.qualifier).with_query_memory(Some(Arc::new(memory)));
        self.env.controls.check_interruption()?;
        Ok(Some(row))
    }

    fn keep_candidate(
        &self,
        parent: &BatchRow,
        child: &BatchRow,
        top: &mut StreamingTopK<'_>,
        cutoff_has_tie: &mut bool,
    ) -> Result<(), QueryError> {
        let memory = self.env.controls.reserve_query_memory(add(
            combined_row_bytes(parent, child)?,
            RESERVATION_OWNER_BYTES,
        )?)?;
        let row = combine_rows(parent, child)?.with_query_memory(Some(Arc::new(memory)));
        top.push_reordered(row, cutoff_has_tie)
    }
}

fn finish(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    slots: QueryMemoryReservation,
    ranked: Vec<BatchRow>,
) -> Result<Vec<BatchRow>, QueryError> {
    let _batch_directory = env.controls.reserve_query_memory(size_of::<Batch>())?;
    finish_projected_top_k(
        ProjectedReadFinalization {
            cassie: env.cassie,
            session: env.session,
            plan,
            user_functions: env.user_functions,
            params: env.params,
            controls: env.controls,
            apply_filter: false,
            apply_sort: false,
            index_usage: None,
        },
        vec![ranked],
        slots,
        None,
    )
}
