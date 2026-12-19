//! One retained heap-dimension build probed by complete authoritative fact batches.

use crate::executor::scan::TypedScanStream;
use crate::executor::typed_batch::join::HashJoinBuild;
use crate::executor::typed_batch::TypedBatch;
use crate::types::{DataType, Value};
use cassie_runtime::memory::retained::{add, value_clone_bytes};
use cassie_runtime::request::ExplainPhase;

use super::super::{
    check_timeout, collection_join_columns, collection_scan_fields, merge_join_keys,
    qualify_column_names, qualify_row, BatchRow, CteContext, JoinExecutionSpec, JoinKind,
    JoinResult, JoinRetentionContext, JoinRetentionPhase, JoinRows, PendingJoinDiagnostic,
    QueryError, QuerySource, SourceExecutionEnv,
};
use cassie_storage::adapter::RowTraversal;

struct FactJoinPlan {
    fact_collection: String,
    fact_fields: Vec<String>,
    fact_key: usize,
    fact_qualifier: String,
    dimension_fields: Vec<crate::types::FieldSchema>,
    dimension_key: usize,
    key_domain: crate::sql::numeric_comparison::NumericComparisonDomain,
}

struct FactJoinSources {
    fact_collection: String,
    fact_fields: Vec<String>,
    dimension: FilteredHeapDimension,
}

struct FactJoinBinding {
    fact_key: usize,
    fact_qualifier: String,
    dimension_fields: Vec<crate::types::FieldSchema>,
    dimension_key: usize,
    key_domain: crate::sql::numeric_comparison::NumericComparisonDomain,
}

pub(in crate::executor::execution::source::source_join) fn try_execute_authoritative_fact_join(
    env: &SourceExecutionEnv<'_>,
    spec: &JoinExecutionSpec<'_>,
    cte_context: &mut CteContext,
    retention: &JoinRetentionContext<'_>,
) -> Result<Option<JoinResult>, QueryError> {
    let Some(plan) = eligible_plan(env, spec, cte_context)? else {
        return Ok(None);
    };
    let Some(mut fact_stream) = TypedScanStream::open_authoritative(
        env.cassie,
        env.session,
        &plan.fact_collection,
        &plan.fact_fields,
        RowTraversal::CompleteSource,
        env.controls,
    )?
    else {
        return Ok(None);
    };
    let (dimension_batches, _) = super::super::super::execute_query_source_with_traversal(
        env,
        spec.right,
        cte_context,
        true,
        None,
        None,
        RowTraversal::CompleteSource,
    )?;
    let (dimension_rows, _dimension_memory) =
        super::super::prepare_join_rows(env, dimension_batches, ExplainPhase::JoinPrepareRight)?;
    let dimension_types = plan
        .dimension_fields
        .iter()
        .map(|field| field.data_type.clone())
        .collect::<Vec<_>>();
    let dimension_batch = if dimension_rows.is_empty() {
        empty_dimension_batch(env, &plan.dimension_fields)?
    } else {
        if dimension_rows[0].entries().len() != dimension_types.len() {
            return Err(QueryError::General(
                "filtered dimension row does not match its declared output shape".to_owned(),
            ));
        }
        super::from_rows(env, &dimension_rows, &dimension_types)?
    };

    retention.enter(JoinRetentionPhase::HashBuild);
    let build = HashJoinBuild::new(
        env.controls,
        &dimension_batch,
        plan.dimension_key,
        plan.key_domain,
        false,
        |_| retention.before(JoinRetentionPhase::HashBuild),
    )?;
    let mut joined = JoinRows::try_new(env.controls)?;
    let probe_metrics = probe_fact_batches(
        env,
        &mut fact_stream,
        &plan,
        &dimension_rows,
        &build,
        retention,
        &mut joined,
    )?;

    Ok(Some(JoinResult::new(
        joined,
        PendingJoinDiagnostic::Typed {
            input_rows: crate::runtime::VectorizedJoinInputRows {
                left: probe_metrics.fact_rows,
                right: dimension_rows.len(),
                build: build.build_rows(),
                probe: probe_metrics.fact_rows,
            },
            matched_rows: probe_metrics.matched_rows,
            batch_size: probe_metrics.batch_size,
            batches: probe_metrics.output_batches,
        },
    )))
}

struct FactProbeMetrics {
    fact_rows: usize,
    output_batches: usize,
    matched_rows: usize,
    batch_size: usize,
}

fn probe_fact_batches(
    env: &SourceExecutionEnv<'_>,
    fact_stream: &mut TypedScanStream<'_>,
    plan: &FactJoinPlan,
    dimension_rows: &[BatchRow],
    build: &HashJoinBuild<'_>,
    retention: &JoinRetentionContext<'_>,
    joined: &mut JoinRows,
) -> Result<FactProbeMetrics, QueryError> {
    let batch_size = env
        .cassie
        .runtime
        .limits()
        .vectorized_join_batch_size
        .max(1);
    let mut metrics = FactProbeMetrics {
        fact_rows: 0,
        output_batches: 0,
        matched_rows: 0,
        batch_size,
    };
    while let Some(fact_batch) = fact_stream.next_batch_bounded(batch_size)? {
        check_timeout(env.controls)?;
        metrics.fact_rows = metrics.fact_rows.saturating_add(fact_batch.len());
        let mut probe = build.probe_batch(&fact_batch, plan.fact_key, false, batch_size)?;
        while let Some(output) = probe.next_batch(usize::MAX)? {
            metrics.output_batches = metrics.output_batches.saturating_add(1);
            check_timeout(env.controls)?;
            for lane in 0..output.batch.len() {
                check_timeout(env.controls)?;
                let Some(dimension_lane) = output.right[lane] else {
                    return Err(QueryError::General(
                        "inner typed join emitted an outer row".to_owned(),
                    ));
                };
                let dimension_row = dimension_rows.get(dimension_lane).ok_or_else(|| {
                    QueryError::General("typed join dimension lane is out of range".to_owned())
                })?;
                let fact_lane = output.left[lane];
                let _fact_row_memory =
                    reserve_fact_output_row(env, &fact_batch, fact_lane, &plan.fact_qualifier)?;
                let fact_row = typed_source_row(env, &fact_batch, fact_lane, &plan.fact_qualifier)?;
                joined.try_push_combined(&fact_row, dimension_row, || {
                    retention.before(JoinRetentionPhase::HashOutput)?;
                    check_timeout(env.controls)?;
                    super::row_from_output(&output.batch, lane, &fact_row, dimension_row).map(Some)
                })?;
                metrics.matched_rows = metrics.matched_rows.saturating_add(1);
            }
        }
    }
    Ok(metrics)
}

pub(super) fn is_eligible(
    env: &SourceExecutionEnv<'_>,
    spec: &JoinExecutionSpec<'_>,
    cte_context: &CteContext,
) -> Result<bool, QueryError> {
    eligible_plan(env, spec, cte_context).map(|plan| plan.is_some())
}

fn eligible_plan(
    env: &SourceExecutionEnv<'_>,
    spec: &JoinExecutionSpec<'_>,
    cte_context: &CteContext,
) -> Result<Option<FactJoinPlan>, QueryError> {
    let Some(sources) = eligible_sources(env, spec) else {
        return Ok(None);
    };
    let Some(binding) = bind_join_keys(env, spec, cte_context, &sources)? else {
        return Ok(None);
    };
    Ok(Some(FactJoinPlan {
        fact_collection: sources.fact_collection,
        fact_fields: sources.fact_fields,
        fact_key: binding.fact_key,
        fact_qualifier: binding.fact_qualifier,
        dimension_fields: binding.dimension_fields,
        dimension_key: binding.dimension_key,
        key_domain: binding.key_domain,
    }))
}

fn eligible_sources(
    env: &SourceExecutionEnv<'_>,
    spec: &JoinExecutionSpec<'_>,
) -> Option<FactJoinSources> {
    let limits = env.cassie.runtime.limits();
    if !limits.vectorized_joins_enabled
        || limits.operator_switching_enabled.is_enabled()
        || !matches!(spec.kind, JoinKind::Inner)
        || spec.row_budget.is_some()
        || spec.scope.visible_to_lateral().is_some()
        || !matches!(spec.traversal, RowTraversal::CompleteSource)
        || super::super::source_contains_lateral(spec.right)
    {
        return None;
    }
    let (Some(fact_collection), Some(dimension)) = (
        crate::sql::physical_collection(spec.left),
        filtered_heap_dimension(spec.right),
    ) else {
        return None;
    };
    let mut fact_fields = collection_scan_fields(env, fact_collection)?;
    fact_fields.push(crate::types::row_identity::ROW_IDENTITY_COLUMN.to_owned());
    if !env
        .cassie
        .catalog
        .collection_storage_mode(fact_collection)
        .is_some_and(crate::catalog::collections::CollectionStorageMode::uses_column_store_storage)
        || env
            .cassie
            .catalog
            .collection_storage_mode(&dimension.collection)
            != Some(crate::catalog::collections::CollectionStorageMode::RowStore)
        || !same_database(env, fact_collection, &dimension.collection)
        || has_source_overlay(env, fact_collection)
        || has_source_overlay(env, &dimension.collection)
        || crate::executor::scan::has_covering_column_index(
            env.cassie,
            fact_collection,
            &fact_fields,
        )
    {
        return None;
    }
    let fact_schema = env.cassie.catalog.get_schema(fact_collection)?;
    if cassie_executor::column_vector_eligibility::type_eligibility(
        fact_schema.fields.iter().map(|field| &field.data_type),
    ) != cassie_executor::column_vector_eligibility::ColumnVectorEligibility::Eligible
    {
        return None;
    }
    Some(FactJoinSources {
        fact_collection: fact_collection.to_owned(),
        fact_fields,
        dimension,
    })
}

fn bind_join_keys(
    env: &SourceExecutionEnv<'_>,
    spec: &JoinExecutionSpec<'_>,
    cte_context: &CteContext,
    sources: &FactJoinSources,
) -> Result<Option<FactJoinBinding>, QueryError> {
    let namespace = crate::executor::execution::cte::context_fields(cte_context, env.controls)?;
    let dimension_fields = crate::sql::binder::source_row_fields(
        spec.right,
        &namespace,
        &env.cassie.catalog,
        env.user_functions,
    )
    .map_err(QueryError::from)?;
    if dimension_fields.is_empty()
        || cassie_executor::column_vector_eligibility::type_eligibility(
            dimension_fields.iter().map(|field| &field.data_type),
        ) != cassie_executor::column_vector_eligibility::ColumnVectorEligibility::Eligible
    {
        return Ok(None);
    }
    let Some(fact_schema) = env.cassie.catalog.get_schema(&sources.fact_collection) else {
        return Ok(None);
    };
    let Some(fact_qualifier) = source_qualifier(spec.left) else {
        return Ok(None);
    };
    let mut left_columns =
        collection_join_columns(env, &sources.fact_collection).unwrap_or_default();
    if matches!(spec.left, QuerySource::Aliased { .. }) {
        left_columns.extend(qualify_column_names(
            sources.fact_fields.clone(),
            &fact_qualifier,
        ));
    }
    let right_columns = qualify_column_names(
        dimension_fields
            .iter()
            .map(|field| field.name.clone())
            .collect(),
        &sources.dimension.alias,
    );
    let Some(keys) = merge_join_keys(spec.on, &left_columns, &right_columns) else {
        return Ok(None);
    };
    if keys.nulls_equal {
        return Ok(None);
    }
    let Some(fact_key) = key_schema_index(&sources.fact_fields, &keys.left) else {
        return Ok(None);
    };
    let Some(dimension_key) = key_schema_index(
        &dimension_fields
            .iter()
            .map(|field| field.name.clone())
            .collect::<Vec<_>>(),
        &keys.right,
    ) else {
        return Ok(None);
    };
    let Some(fact_data_type) = fact_schema
        .fields
        .get(fact_key)
        .map(|field| &field.data_type)
    else {
        return Ok(None);
    };
    let Some(dimension_data_type) = dimension_fields
        .get(dimension_key)
        .map(|field| &field.data_type)
    else {
        return Ok(None);
    };
    if fact_data_type != dimension_data_type
        || !matches!(
            fact_data_type,
            DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Boolean
        )
        || crate::executor::typed_batch::capability::join_keys(fact_data_type, dimension_data_type)
            != crate::executor::typed_batch::capability::Capability::NativeTyped
    {
        return Ok(None);
    }
    Ok(Some(FactJoinBinding {
        fact_key,
        fact_qualifier,
        dimension_fields,
        dimension_key,
        key_domain: keys.domain,
    }))
}

struct FilteredHeapDimension {
    collection: String,
    alias: String,
}

fn filtered_heap_dimension(source: &QuerySource) -> Option<FilteredHeapDimension> {
    let QuerySource::Subquery {
        alias,
        select,
        lateral: false,
    } = source
    else {
        return None;
    };
    if !select.ctes.is_empty()
        || select.distinct
        || !select.distinct_on.is_empty()
        || !select.group_by.is_empty()
        || select.having.is_some()
        || !select.order.is_empty()
        || select.limit.is_some()
        || select.offset.is_some()
        || select.set.is_some()
        || !select
            .projection
            .iter()
            .all(|item| matches!(item, crate::sql::SelectItem::Column { alias: None, .. }))
        || !select
            .filter
            .as_ref()
            .is_some_and(is_boolean_equality_filter)
    {
        return None;
    }
    if !matches!(select.source, QuerySource::Collection(_)) {
        return None;
    }
    let collection = crate::sql::physical_collection(&select.source)?.to_owned();
    Some(FilteredHeapDimension {
        collection,
        alias: alias.clone(),
    })
}

fn is_boolean_equality_filter(expression: &crate::sql::ast::Expr) -> bool {
    let crate::sql::ast::Expr::Binary {
        left,
        op: crate::sql::ast::BinaryOp::Eq,
        right,
    } = expression
    else {
        return false;
    };
    matches!(
        (left.as_ref(), right.as_ref()),
        (
            crate::sql::ast::Expr::Column(_),
            crate::sql::ast::Expr::BoolLiteral(_)
        ) | (
            crate::sql::ast::Expr::BoolLiteral(_),
            crate::sql::ast::Expr::Column(_)
        )
    )
}

fn same_database(env: &SourceExecutionEnv<'_>, fact: &str, dimension: &str) -> bool {
    let default = env.cassie.default_database.as_str();
    crate::catalog::relation_database_name(fact)
        .as_deref()
        .unwrap_or(default)
        .eq_ignore_ascii_case(
            crate::catalog::relation_database_name(dimension)
                .as_deref()
                .unwrap_or(default),
        )
}

fn has_source_overlay(env: &SourceExecutionEnv<'_>, collection: &str) -> bool {
    env.session
        .is_some_and(|session| session.has_collection_changes(collection))
}

fn source_qualifier(source: &QuerySource) -> Option<String> {
    match source {
        QuerySource::Aliased { alias, .. } => Some(cassie_binder::aliases::qualifier(alias)),
        QuerySource::Collection(name) => Some(name.to_string()),
        _ => None,
    }
}

fn key_schema_index(fields: &[String], key: &str) -> Option<usize> {
    let candidates = crate::sql::ColumnIdentifierPath::parse(key)
        .ok()?
        .row_lookup_candidates();
    fields
        .iter()
        .position(|field| candidates.iter().any(|candidate| candidate == field))
        .or_else(|| {
            candidates
                .iter()
                .any(|candidate| crate::types::row_identity::is_legacy_id_column(candidate))
                .then(|| {
                    fields
                        .iter()
                        .position(|field| crate::types::row_identity::is_row_identity_column(field))
                })
                .flatten()
        })
}

fn empty_dimension_batch(
    env: &SourceExecutionEnv<'_>,
    fields: &[crate::types::FieldSchema],
) -> Result<TypedBatch, QueryError> {
    let schema = fields
        .iter()
        .map(|field| (field.name.clone(), field.data_type.clone()))
        .collect::<Vec<_>>();
    let columns = schema
        .iter()
        .map(|_| Vec::<Value>::new())
        .collect::<Vec<_>>();
    TypedBatch::from_columns(env.controls, &schema, &columns, 0, None)
}

fn reserve_fact_output_row(
    env: &SourceExecutionEnv<'_>,
    batch: &TypedBatch,
    lane: usize,
    qualifier: &str,
) -> Result<cassie_runtime::controls::QueryMemoryReservation, QueryError> {
    let fields = batch.schema();
    let names = fields
        .iter()
        .try_fold(0, |bytes, (name, _)| add(bytes, name.len()))?;
    let values = fields
        .iter()
        .enumerate()
        .try_fold(0, |bytes, (column, _)| {
            check_timeout(env.controls)?;
            let cell = batch.cell(column, lane)?;
            let bytes_for_cell = match cell {
                crate::executor::typed_batch::Cell::Text(value) => value.len(),
                crate::executor::typed_batch::Cell::Scalar(value) => value_clone_bytes(value)?,
                crate::executor::typed_batch::Cell::Null
                | crate::executor::typed_batch::Cell::Integer(_)
                | crate::executor::typed_batch::Cell::Float(_)
                | crate::executor::typed_batch::Cell::Boolean(_) => 0,
            };
            add(bytes, bytes_for_cell).map_err(QueryError::from)
        })?;
    let _scratch = super::super::super::source_collection::qualification_scratch(env, qualifier)?;
    let mut bytes = super::super::super::source_collection::qualification_bytes(
        qualifier,
        fields.len(),
        names,
        0,
        0,
    )?;
    bytes = add(bytes, values)?;
    Ok(env.controls.reserve_query_memory(bytes)?)
}

fn typed_source_row(
    env: &SourceExecutionEnv<'_>,
    batch: &TypedBatch,
    lane: usize,
    qualifier: &str,
) -> Result<BatchRow, QueryError> {
    let mut entries = Vec::with_capacity(batch.schema().len());
    for (column, (name, _)) in batch.schema().iter().enumerate() {
        check_timeout(env.controls)?;
        entries.push((name.clone(), batch.cell(column, lane)?.to_owned()));
    }
    Ok(qualify_row(BatchRow::new(entries), qualifier))
}
