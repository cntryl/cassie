//! Bound the SQL page over an exact, uncovered scalar range on a pinned `RowStore`.
use crate::app::StatementReadControls;
use cassie_storage::adapter::QueryStorageRequest;
use std::mem::size_of;
use std::num::NonZeroUsize;
use std::sync::Arc;

use super::{
    prefix_top_k::direct_order_and_projection, record_scalar_index_read_path,
    ScalarIndexPredicateResolution, ScalarIndexReadSpec,
};
use crate::catalog::{self, CollectionStorageMode};
use crate::executor::batch::{Batch, BatchRow};
use crate::executor::execution::projected_read::{
    finish_projected_top_k, projected_scan_limit, ProjectedReadFinalization,
    ProjectedReadIndexUsage,
};
use crate::executor::sort::{EvalInput, StreamingTopK};
use crate::executor::{scan, QueryError};
use crate::sql::ast::{Expr, OrderExpr, QuerySource, TransactionIsolation};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::is_identity_reference;
use cassie_catalog::CollectionSchema;
use cassie_planner::physical::{ScalarIndexNullKeys, ScalarIndexPlanPath};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned as owned_memory;
use cassie_runtime::memory::retained::add;
use cassie_storage::adapter::StatementRowStoreIndex;

type Finalization<'a> = ProjectedReadFinalization<'a>;

const RESERVATION_OWNER_BYTES: usize = size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>();

pub(super) fn try_execute(
    finalization: Finalization<'_>,
    spec: &ScalarIndexReadSpec,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    #[cfg(test)]
    if super::range_top_k_tests::force_ordinary() {
        return Ok(None);
    }
    let Some(window) = supported_window(finalization, spec) else {
        return Ok(None);
    };
    if !ordinary_owner(finalization, spec)? {
        return Ok(None);
    }
    let Some(page) = collect(finalization, spec, window)? else {
        // Leave legacy scalar materialization in charge if the pinned identity
        // was unavailable, a point was missing, or a full SQL peer could
        // change the output. All candidate owners have already unwound.
        return Ok(None);
    };
    let (mut slots, ranked) = (page.rows.1, page.rows.0);
    slots.absorb(
        finalization
            .controls
            .reserve_query_memory(size_of::<Batch>())?,
    );
    let rows = finish_projected_top_k(
        ProjectedReadFinalization {
            apply_sort: false,
            index_usage: Some(ProjectedReadIndexUsage::SelectedScalarIndexFallback),
            ..finalization
        },
        vec![ranked],
        slots,
        None,
    )?;
    finalization.controls.check_interruption()?;
    record_scalar_index_read_path(finalization.cassie, spec, page.entries);
    #[cfg(test)]
    super::range_top_k_tests::completed(super::range_top_k_tests::Observation {
        entries: page.entries,
        fetched: page.fetched,
        retained_peak: page.retained_peak,
    });
    Ok(Some(rows))
}

fn supported_window(
    finalization: Finalization<'_>,
    spec: &ScalarIndexReadSpec,
) -> Option<NonZeroUsize> {
    let plan = finalization.plan;
    let index = &spec.index;
    if spec.covered
        || spec.sort_applied
        || spec.path != ScalarIndexPlanPath::RangeScan
        || !matches!(
            spec.predicate_resolution,
            ScalarIndexPredicateResolution::Exact
        )
        || spec.null_keys != ScalarIndexNullKeys::Excluded
        || spec.request.limit.is_some()
        || (spec.request.lower_bound.is_none() && spec.request.upper_bound.is_none())
        || !spec.timestamp_fields.is_empty()
        || index.predicate.is_some()
        || !index.expressions.is_empty()
        || index.jsonb_key_version().is_some()
        || index.access_method() != "btree"
        || finalization.controls.uses_relational_cte_boundary()
        || !matches!(&plan.source, QuerySource::Collection(name) if name == &spec.collection)
        || !direct_order_and_projection(plan)
    {
        return None;
    }
    let limit = usize::try_from(plan.limit_value()?).ok()?;
    if limit == 0 || limit > finalization.controls.max_result_rows {
        return None;
    }
    projected_scan_limit(plan.limit_value(), plan.offset_value()).and_then(NonZeroUsize::new)
}

fn ordinary_owner(
    finalization: Finalization<'_>,
    spec: &ScalarIndexReadSpec,
) -> Result<bool, QueryError> {
    let Some(owner) = finalization.controls.statement_read() else {
        return Ok(false);
    };
    let Some(database) = catalog::relation_database_name(&spec.collection) else {
        return Ok(false);
    };
    if let Some(session) = finalization.session {
        if session.has_collection_changes(&spec.collection)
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
    finalization.controls.check_interruption()?;
    finalization.cassie.check_storage_recovery_required()?;
    Ok(owner.matches_current_family(&finalization.cassie.midge, &database)?)
}

struct Page {
    rows: (Vec<BatchRow>, QueryMemoryReservation),
    entries: usize,
    #[cfg(test)]
    fetched: usize,
    #[cfg(test)]
    retained_peak: usize,
}

fn collect(
    finalization: Finalization<'_>,
    spec: &ScalarIndexReadSpec,
    window: NonZeroUsize,
) -> Result<Option<Page>, QueryError> {
    let catalog = &finalization.cassie.catalog;
    #[cfg(test)]
    super::range_top_k_tests::before_schema(catalog);
    if catalog.collection_storage_mode(&spec.collection) != Some(CollectionStorageMode::RowStore) {
        return Ok(None);
    }
    let Some(relation_id) = catalog.collection_storage_id(&spec.collection) else {
        return Ok(None);
    };
    let controls = finalization.controls;
    let (schema, _schema_memory) =
        catalog.clone_schema_with_controls(&spec.collection, controls)?;
    let Some(schema) = schema.as_ref() else {
        return Ok(None);
    };
    let Some(owner) = ownership(finalization, spec, schema, relation_id)? else {
        return Ok(None);
    };
    let reader = ProjectedRowReader::new(finalization, spec, schema)?;
    if !reader.matches_pinned_fields(&owner, &finalization.plan.order) {
        return Ok(None);
    }
    let eval = EvalInput {
        order: &finalization.plan.order,
        projection: &finalization.plan.projection,
        params: finalization.params,
        search_context: None,
        user_functions: finalization.user_functions,
        session: finalization.session,
    };
    let top = StreamingTopK::new(window, eval, controls)?;
    visit_range(finalization, spec, &owner, reader, top)
}

fn ownership<'a>(
    finalization: Finalization<'a>,
    spec: &'a ScalarIndexReadSpec,
    schema: &CollectionSchema,
    relation_id: u64,
) -> Result<Option<StatementRowStoreIndex<'a>>, QueryError> {
    let (_constraint_memory, constraints) = {
        let (constraints, memory) = finalization
            .cassie
            .catalog
            .retain_row_constraints(&spec.collection, finalization.controls)?;
        (memory, constraints)
    };
    let mut primary_keys = constraints
        .iter()
        .filter(|constraint| constraint.primary_key);
    let Some(primary_key) = primary_keys.next() else {
        return Ok(None);
    };
    if primary_keys.next().is_some()
        || catalog::is_composite_primary_key_member(primary_key, &constraints)
    {
        return Ok(None);
    }
    let index = &spec.index;
    let fields = if index.fields.is_empty() {
        std::slice::from_ref(&index.field)
    } else {
        index.fields.as_slice()
    };
    let (_required_memory, mut required) = {
        let admission = finalization.controls.reserve_query_memory(0)?;
        let (required, memory) = owned_memory::try_reserve_vec(fields.len(), &admission)?;
        (memory, required)
    };
    for (position, name) in fields.iter().enumerate() {
        let Some(field) = schema.field(name) else {
            return Ok(None);
        };
        if field.domain.is_some()
            || index.key_option(position, "collation").is_some()
            || index.key_option(position, "operator_class").is_some()
        {
            return Ok(None);
        }
        required.push((name.as_str(), &field.data_type));
    }
    let storage = finalization.controls.storage_request();
    Ok(finalization.cassie.midge.statement_row_store_index(
        index,
        relation_id,
        &primary_key.field,
        &required,
        &storage,
    )?)
}

fn visit_range(
    finalization: Finalization<'_>,
    spec: &ScalarIndexReadSpec,
    owner: &StatementRowStoreIndex<'_>,
    reader: ProjectedRowReader<'_>,
    mut top: StreamingTopK<'_>,
) -> Result<Option<Page>, QueryError> {
    let controls = finalization.controls;
    let mut entries = 0;
    let mut missing = false;
    let mut cutoff_has_tie = false;
    #[cfg(test)]
    let mut fetched = 0;
    #[cfg(test)]
    let mut retained_peak = 0;
    // The verified locator and this cursor both resolve to the active
    // statement's native transaction for this database. The point fetch
    // below uses the same transaction through the explicit owner.
    finalization.cassie.midge.visit_scalar_index_documents(
        owner.index(),
        &spec.request,
        &controls.storage_request(),
        |hit| -> Result<bool, QueryError> {
            entries += 1;
            #[cfg(test)]
            super::range_top_k_tests::before_fetch();
            let Some(row) = reader.read(owner, &hit.id)? else {
                missing = true;
                return Ok(false);
            };
            top.push_reordered(row, &mut cutoff_has_tie)?;
            #[cfg(test)]
            {
                fetched += 1;
                retained_peak = retained_peak.max(top.len());
            }
            Ok(true)
        },
    )?;
    drop(reader);
    if missing {
        return Ok(None);
    }
    let result = top.into_unambiguous_rows(cutoff_has_tie)?;
    Ok(result.map(|rows| Page {
        rows,
        entries,
        #[cfg(test)]
        fetched,
        #[cfg(test)]
        retained_peak,
    }))
}

struct ProjectedRowReader<'a> {
    schema: &'a CollectionSchema,
    fields: &'a [String],
    controls: &'a QueryExecutionControls,
    row_overhead: usize,
    _identifier_scratch: QueryMemoryReservation,
}

impl<'a> ProjectedRowReader<'a> {
    fn new(
        finalization: Finalization<'a>,
        spec: &'a ScalarIndexReadSpec,
        schema: &'a CollectionSchema,
    ) -> Result<Self, QueryError> {
        let controls = finalization.controls;
        let longest_reference = spec
            .scan_fields
            .iter()
            .map(String::len)
            .chain(
                finalization
                    .plan
                    .order
                    .iter()
                    .filter_map(|order| match &order.expr {
                        Expr::Column(name) => Some(name.len()),
                        _ => None,
                    }),
            )
            .max()
            .unwrap_or_default();
        let identifier_bytes = scan::identifier_scratch_bytes(longest_reference, Some(schema))?;
        let scratch = controls.reserve_query_memory(identifier_bytes)?;
        let row_overhead = add(
            scan::projected_lookup_bytes(&spec.scan_fields, Some(schema))?,
            RESERVATION_OWNER_BYTES,
        )?;
        Ok(Self {
            schema,
            fields: &spec.scan_fields,
            controls,
            row_overhead,
            _identifier_scratch: scratch,
        })
    }

    fn matches_pinned_fields(
        &self,
        owner: &StatementRowStoreIndex<'_>,
        order: &[OrderExpr],
    ) -> bool {
        let order_fields = order.iter().filter_map(|order| match &order.expr {
            Expr::Column(name) => Some(name),
            _ => None,
        });
        self.fields.iter().chain(order_fields).all(|name| {
            if is_identity_reference(name, self.schema.declares_id()) {
                return true;
            }
            // Resolve the same lexical reference as projected conversion.
            ColumnIdentifierPath::parse(name).is_ok_and(|reference| {
                self.schema
                    .fields
                    .iter()
                    .find(|field| reference.matches_field_name(&field.name))
                    .is_some_and(|field| owner.matches_row_field(&field.name, &field.data_type))
            })
        })
    }

    fn read(
        &self,
        owner: &StatementRowStoreIndex<'_>,
        id: &str,
    ) -> Result<Option<BatchRow>, QueryError> {
        let Some(document) = owner.read_document(id, &self.controls.storage_request())? else {
            return Ok(None);
        };
        let (_document_memory, document) = {
            let (document, memory) = document.into_parts();
            (memory, document)
        };
        let schema = Some(self.schema);
        let bytes = scan::projected_row_bytes(&document, self.fields, schema)?;
        let memory = self
            .controls
            .reserve_query_memory(add(bytes, self.row_overhead)?)?;
        let row = scan::projected_document_to_row(&document, self.fields, schema)
            .with_query_memory(Some(Arc::new(memory)));
        Ok(Some(scan::hydrate_character_arrays(row, self.controls)?))
    }
}
