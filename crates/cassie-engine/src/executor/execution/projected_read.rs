use super::{
    batch, catalog, ensure_query_memory_budget, filter, projection, scan, sort, virtual_views,
    BatchRow, BinaryOp, Cassie, CassieSession, ExecutionBreakdownDurations, Expr, FunctionMeta,
    HashMap, Instant, LogicalPlan, QueryError, QueryExecutionControls, SelectItem, Value,
};

use crate::executor::retained_memory::{add, grown_capacity, mul};
use crate::runtime::QueryMemoryReservation;
use std::mem::size_of;

mod breakdown;
#[path = "projected_read/specialized.rs"]
mod specialized;
#[path = "projected_read/typed.rs"]
mod typed;
pub(super) use typed::prune_stream;
pub(super) use typed::{explain_shape, ProjectedShape};

#[cfg(test)]
mod handoff_tests;

pub(super) use breakdown::execute_projected_filtered_read_with_breakdown;

// `_id` is the only name that unconditionally means Cassie's reserved
// internal document identity here. A bare `id` reference only ever reaches
// this executor as `_id` when the target schema has no `id` field of its
// own: `crate::planner::logical::rewrite_reserved_id_references` rewrites
// it at the logical-plan level before physical planning runs, so by the
// time this function is consulted, `id` has already become an ordinary
// column name whenever it needs to be.
pub(super) use crate::types::row_identity::is_row_identity_column as is_row_id_column;

pub(super) fn json_to_query_value(value: &serde_json::Value) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    if let Some(value) = value.as_str() {
        return Value::String(value.to_string());
    }
    if let Some(value) = value.as_bool() {
        return Value::Bool(value);
    }
    if let Some(value) = value.as_i64() {
        return Value::Int64(value);
    }
    if let Some(value) = value.as_u64().and_then(|value| i64::try_from(value).ok()) {
        return Value::Int64(value);
    }
    if let Some(value) = value.as_f64() {
        return Value::Float64(value);
    }
    Value::Json(value.clone())
}

fn record_projected_source_scan(cassie: &Cassie, spec: &ProjectedFilteredReadSpec, rows: usize) {
    cassie
        .runtime
        .record_read_path_collection_scan(&spec.collection, spec.scan_fields.len(), rows);
}

pub(super) fn execute_projected_filtered_read(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some(spec) = projected_filtered_read_spec(plan) else {
        return typed::try_execute_rows(cassie, session, plan, user_functions, params, controls);
    };
    if virtual_views::schema(&spec.collection).is_some()
        || cassie.catalog.get_view(&spec.collection).is_some()
    {
        return Ok(None);
    }
    if let Some(rows) =
        specialized::try_execute(cassie, session, plan, user_functions, params, controls)?
    {
        return Ok(Some(rows));
    }

    if let Some(spec) = point_lookup_read_spec(plan, params) {
        return Ok(Some(execute_projected_point_lookup_read(
            cassie,
            session,
            user_functions,
            params,
            controls,
            plan,
            &spec,
        )?));
    }

    if let Some((rows, _)) =
        typed::try_execute(cassie, session, plan, user_functions, params, controls)?
    {
        return Ok(Some(rows));
    }

    let pushdown_filter = plan
        .filter
        .as_ref()
        .and_then(projected_scan_pushdown_filter);
    let column_filter = plan.filter.as_ref().and_then(column_batch_scan_filter);
    let scan_limit = projected_result_scan_limit(plan, controls, spec.scan_limit);
    if pushdown_filter.is_none() && column_filter.is_none() {
        if let Some(mut stream) = scan::projected_scan_stream_with_traversal(
            cassie,
            session,
            &spec.collection,
            &spec.scan_fields,
            scan_limit,
            super::source::source_traversal(plan),
            controls,
        )? {
            let rows = scan::collect_projected_stream_rows(&mut stream, controls)?;
            scan::record_streamed_column_batch_fallback(
                cassie,
                session,
                (&spec.collection, &spec.scan_fields),
                rows.len(),
            );
            record_projected_source_scan(cassie, &spec, rows.len());
            let batches = batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE);
            return Ok(Some(finalize_projected_filtered_read(
                ProjectedReadFinalization {
                    cassie,
                    session,
                    plan,
                    user_functions,
                    params,
                    controls,
                    apply_filter: true,
                    apply_sort: true,
                    index_usage: None,
                },
                batches,
            )?));
        }
    }
    let request = scan::ProjectedFilteredScanRequest {
        collection: &spec.collection,
        fields: &spec.scan_fields,
        limit: scan_limit,
        traversal: super::source::source_traversal(plan),
        document_filter: pushdown_filter.as_ref(),
        column_filter: column_filter.as_ref(),
        controls,
    };
    let batches = scan::scan_projected_filtered(cassie, session, &request)?;

    let rows = batches.iter().map(Vec::len).sum::<usize>();
    record_projected_source_scan(cassie, &spec, rows);

    Ok(Some(finalize_projected_filtered_read(
        ProjectedReadFinalization {
            cassie,
            session,
            plan,
            user_functions,
            params,
            controls,
            apply_filter: pushdown_filter.is_none(),
            apply_sort: true,
            index_usage: None,
        },
        batches,
    )?))
}

#[derive(Debug, Clone, Copy)]
pub(super) enum ProjectedReadIndexUsage {
    CoveringScalarIndex,
    SelectedScalarIndexFallback,
}

#[derive(Clone, Copy)]
pub(super) struct ProjectedReadFinalization<'a> {
    pub cassie: &'a Cassie,
    pub session: Option<&'a CassieSession>,
    pub plan: &'a LogicalPlan,
    pub user_functions: &'a HashMap<String, FunctionMeta>,
    pub params: &'a [Value],
    pub controls: &'a QueryExecutionControls,
    pub apply_filter: bool,
    pub apply_sort: bool,
    pub index_usage: Option<ProjectedReadIndexUsage>,
}

pub(super) fn finalize_projected_filtered_read(
    finalization: ProjectedReadFinalization<'_>,
    batches: Vec<batch::Batch>,
) -> Result<Vec<BatchRow>, QueryError> {
    finalize_projected_filtered_read_with_index_usage(
        ProjectedReadFinalization {
            index_usage: None,
            ..finalization
        },
        batches,
    )
}

pub(super) fn finalize_projected_filtered_read_with_index_usage(
    finalization: ProjectedReadFinalization<'_>,
    mut batches: Vec<batch::Batch>,
) -> Result<Vec<BatchRow>, QueryError> {
    if let Some(collection) = crate::sql::physical_collection(&finalization.plan.source) {
        let schema = finalization.cassie.catalog.get_schema(collection);
        for row in batches.iter_mut().flatten() {
            scan::attach_row_types(row, schema.as_ref());
        }
    }
    if let crate::sql::ast::QuerySource::Aliased { alias, .. } = &finalization.plan.source {
        // Physical reads use canonical stored field keys. Retain the source's
        // namespace as row aliases before evaluating qualified expressions.
        let qualifier = crate::sql::binder::alias_row_qualifier(alias);
        for batch in &mut batches {
            *batch = std::mem::take(batch)
                .into_iter()
                .map(|row| super::source::qualify_row(row, &qualifier))
                .collect();
        }
    }
    let mut batch_memory = ensure_query_memory_budget(finalization.controls, &batches)?;
    let mut filter_slots = None;
    if let Some(filter_expr) = finalization
        .plan
        .filter
        .as_ref()
        .filter(|_| finalization.apply_filter)
    {
        let (filtered_batches, slots) =
            filter_projected_batches(finalization, batches, filter_expr)?;
        batches = filtered_batches;
        filter_slots = Some(slots);
        // The filter can only remove rows. Keep the existing reservation for the
        // surviving backing rather than admitting it a second time.
        batch_memory.shrink_to(super::dispatch::estimate_batch_bytes(&batches));
    }

    let mut heap_top_k_collection_name = None;
    if finalization.apply_sort && !finalization.plan.order.is_empty() {
        (batches, heap_top_k_collection_name) = sort_projected_batches(
            batches,
            finalization.plan,
            finalization.params,
            finalization.user_functions,
            finalization.session,
            finalization.controls,
        )?;
        drop(filter_slots.take());
        // Sorting moves the same rows, and top-k can discard some of them.
        batch_memory.shrink_to(super::dispatch::estimate_batch_bytes(&batches));
    }

    let (projected_output_memory, projection_slice_memory) =
        super::projection_handoff::ProjectionOutputMemory::admit(
            finalization.controls,
            &batches,
            &finalization.plan.projection,
            true,
            false,
        )?;
    let mut projected_batches = projection::project_batches(
        batches,
        &finalization.plan.projection,
        finalization.params,
        None,
        finalization.user_functions,
        finalization.session,
    )?;
    drop(filter_slots);
    drop(batch_memory);
    let projected_output_memory =
        projected_output_memory.retain(finalization.controls, &mut projected_batches)?;

    let batches = slice_batches_for_plan(
        projected_batches,
        finalization.plan.offset_value(),
        finalization.plan.limit_value(),
    );

    let rows = batch::try_flatten_batches(batches)?;
    drop(projected_output_memory);
    drop(projection_slice_memory);
    if let Some(collection) = heap_top_k_collection_name {
        finalization
            .cassie
            .runtime
            .record_read_path_heap_top_k(&collection, rows.len());
    }
    record_covering_index_usage(
        finalization.cassie,
        finalization.plan,
        rows.len(),
        finalization.index_usage,
    );

    Ok(rows)
}

fn filter_projected_batches(
    finalization: ProjectedReadFinalization<'_>,
    batches: Vec<batch::Batch>,
    filter_expr: &Expr,
) -> Result<(Vec<batch::Batch>, QueryMemoryReservation), QueryError> {
    // Filtering moves row bodies but builds replacement arrays while draining
    // the old ones. Admit the new headers and row slots through their handoff.
    let headers = mul(grown_capacity(batches.len(), 4)?, size_of::<batch::Batch>())?;
    let slots = batches.iter().try_fold(headers, |bytes, batch| {
        add(bytes, mul(batch.len(), size_of::<BatchRow>())?)
    })?;
    let memory = finalization.controls.reserve_query_memory(slots)?;
    let filtered = filter::filter_batches_with_controls(
        batches,
        filter_expr,
        finalization.params,
        None,
        finalization.user_functions,
        finalization.session,
        finalization.controls,
    )?;
    Ok((filtered, memory))
}

fn execute_projected_point_lookup_read(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    user_functions: &HashMap<String, FunctionMeta>,
    params: &[Value],
    controls: &QueryExecutionControls,
    plan: &LogicalPlan,
    spec: &PointLookupReadSpec,
) -> Result<Vec<BatchRow>, QueryError> {
    let Some(document) = cassie
        .get_document_for_session(session, &spec.collection, &spec.row_id)
        .map_err(|error| QueryError::General(error.to_string()))?
    else {
        cassie
            .runtime
            .record_read_path_point_lookup(&spec.collection, false);
        return Ok(Vec::new());
    };

    cassie
        .runtime
        .record_read_path_point_lookup(&spec.collection, true);
    let schema = cassie.catalog.get_schema(&spec.collection);
    let row = scan::projected_document_to_row(&document, &spec.scan_fields, schema.as_ref());
    let row = scan::hydrate_character_arrays(row, controls)?;
    let batches = vec![vec![row]];

    finalize_projected_filtered_read(
        ProjectedReadFinalization {
            cassie,
            session,
            plan,
            user_functions,
            params,
            controls,
            apply_filter: false,
            apply_sort: true,
            index_usage: None,
        },
        batches,
    )
}

pub(super) struct ProjectedFilteredReadSpec {
    pub(super) collection: String,
    pub(super) scan_fields: Vec<String>,
    pub(super) scan_limit: Option<usize>,
}

#[derive(Debug, Clone)]
struct PointLookupReadSpec {
    collection: String,
    row_id: String,
    scan_fields: Vec<String>,
}

pub(super) fn projected_filtered_read_spec(
    plan: &LogicalPlan,
) -> Option<ProjectedFilteredReadSpec> {
    if plan.command.is_some()
        || !plan.ctes.is_empty()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || plan.set.is_some()
    {
        return None;
    }

    let collection = crate::sql::physical_collection(&plan.source)?;
    let filter_columns = match plan.filter.as_ref() {
        Some(filter) => projected_scan_filter_columns(filter)?,
        None => Vec::new(),
    };
    let projection_columns = plan
        .projection
        .iter()
        .map(|item| match item {
            SelectItem::Column { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if projection_columns.is_empty() {
        return None;
    }
    let order_columns = projected_order_columns(plan)?;

    let mut scan_fields = Vec::new();
    for column in projection_columns
        .into_iter()
        .chain(filter_columns)
        .chain(order_columns)
    {
        let column = crate::sql::ColumnIdentifierPath::reference_field_key(&column);
        if is_row_id_column(&column) || scan_fields.contains(&column) {
            continue;
        }
        scan_fields.push(column);
    }

    let scan_limit = if plan.filter.is_none() && plan.order.is_empty() {
        projected_scan_limit(plan.limit_value(), plan.offset_value())
    } else {
        None
    };

    Some(ProjectedFilteredReadSpec {
        collection: collection.to_string(),
        scan_fields,
        scan_limit,
    })
}

fn point_lookup_read_spec(plan: &LogicalPlan, params: &[Value]) -> Option<PointLookupReadSpec> {
    if plan.offset_value().is_some_and(|offset| offset > 0) {
        return None;
    }

    let projected = projected_filtered_read_spec(plan)?;
    let filter = plan.filter.as_ref()?;
    let row_id = point_lookup_row_id(filter, params)?;

    Some(PointLookupReadSpec {
        collection: projected.collection,
        row_id,
        scan_fields: projected.scan_fields,
    })
}

fn point_lookup_row_id(filter: &Expr, params: &[Value]) -> Option<String> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = filter
    else {
        return None;
    };

    match (left.as_ref(), right.as_ref()) {
        (Expr::Column(column), value) if is_row_id_column(column) => {
            point_lookup_value_to_row_id(value, params)
        }
        (value, Expr::Column(column)) if is_row_id_column(column) => {
            point_lookup_value_to_row_id(value, params)
        }
        _ => None,
    }
}

pub(super) fn point_lookup_value_to_row_id(expr: &Expr, params: &[Value]) -> Option<String> {
    match expr {
        Expr::StringLiteral(value) => Some(value.clone()),
        Expr::NumberLiteral(value) => row_id_from_number(*value),
        Expr::IntegerLiteral(value) => Some(value.to_string()),
        Expr::BoolLiteral(value) => Some(value.to_string()),
        Expr::Param(index) => params.get(*index).and_then(row_id_from_value),
        _ => None,
    }
}

fn row_id_from_value(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Int64(value) => Some(value.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Float64(value) => Some(value.to_string()),
        _ => None,
    }
}

fn row_id_from_number(value: f64) -> Option<String> {
    if !value.is_finite() {
        return None;
    }

    if value.fract() == 0.0 {
        if let Ok(integer) = format!("{value:.0}").parse::<i64>() {
            return Some(integer.to_string());
        }
    }

    Some(value.to_string())
}

fn projected_order_columns(plan: &LogicalPlan) -> Option<Vec<String>> {
    let mut fields = Vec::new();
    for order in &plan.order {
        let Expr::Column(column) = &order.expr else {
            return None;
        };
        if !fields.iter().any(|field: &String| field == column) {
            fields.push(column.clone());
        }
    }
    Some(fields)
}

fn sort_projected_batches(
    batches: Vec<Vec<BatchRow>>,
    plan: &LogicalPlan,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<(Vec<Vec<BatchRow>>, Option<String>), QueryError> {
    if let Some(top_needed) = projected_scan_limit(plan.limit_value(), plan.offset_value()) {
        let eval = sort::EvalInput {
            order: &plan.order,
            projection: &plan.projection,
            params,
            search_context: None,
            user_functions,
            session,
        };
        return Ok((
            sort::top_k_batches_with_controls(batches, &eval, top_needed, controls)?,
            heap_top_k_collection(plan),
        ));
    }

    let eval = sort::EvalInput {
        order: &plan.order,
        projection: &plan.projection,
        params,
        search_context: None,
        user_functions,
        session,
    };
    Ok((
        sort::sort_batches_with_controls(batches, &eval, controls)?,
        None,
    ))
}

fn covering_index_for_plan(cassie: &Cassie, plan: &LogicalPlan) -> Option<catalog::IndexMeta> {
    let collection = crate::sql::physical_collection(&plan.source)?;
    let indexes = cassie.catalog.list_indexes(collection);
    let cardinality_stats =
        std::collections::HashMap::<String, crate::catalog::CollectionCardinalityStats>::new();
    let physical = crate::planner::physical::build_with_indexes_and_not_null_fields(
        plan.clone(),
        indexes.as_slice(),
        &cassie.catalog.not_null_fields(collection),
        &cardinality_stats,
    );
    let selected = physical.read.selected_index?;
    physical
        .read
        .covered_index
        .then(|| indexes.into_iter().find(|index| index.name == selected))
        .flatten()
}

fn selected_scalar_index_for_plan(
    cassie: &Cassie,
    plan: &LogicalPlan,
) -> Option<catalog::IndexMeta> {
    let collection = crate::sql::physical_collection(&plan.source)?;
    let indexes = cassie.catalog.list_indexes(collection);
    let cardinality_stats =
        std::collections::HashMap::<String, crate::catalog::CollectionCardinalityStats>::new();
    let physical = crate::planner::physical::build_with_indexes_and_not_null_fields(
        plan.clone(),
        indexes.as_slice(),
        &cassie.catalog.not_null_fields(collection),
        &cardinality_stats,
    );
    let selected = physical.read.selected_index?;
    indexes.into_iter().find(|index| index.name == selected)
}

fn projected_scan_limit(limit: Option<i64>, offset: Option<i64>) -> Option<usize> {
    let limit = limit?;
    let limit = usize::try_from(limit.max(0)).ok()?;
    let offset = usize::try_from(offset.unwrap_or(0).max(0)).ok()?;
    limit.checked_add(offset)
}

fn projected_result_scan_limit(
    plan: &LogicalPlan,
    controls: &QueryExecutionControls,
    planned_limit: Option<usize>,
) -> Option<usize> {
    if plan.filter.is_some() || !plan.order.is_empty() {
        return planned_limit;
    }
    // Rows skipped by OFFSET are not result rows, so the cap is measured after them.
    let offset = plan
        .offset_value()
        .and_then(|offset| usize::try_from(offset.max(0)).ok())
        .unwrap_or(0);
    let result_cap = controls
        .max_result_rows
        .saturating_add(1)
        .saturating_add(offset);
    Some(planned_limit.unwrap_or(result_cap).min(result_cap))
}

fn heap_top_k_collection(plan: &LogicalPlan) -> Option<String> {
    crate::sql::physical_collection(&plan.source).map(str::to_string)
}

pub(super) fn projected_scan_pushdown_filter(expr: &Expr) -> Option<scan::ProjectedDocumentFilter> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = expr
    else {
        return None;
    };

    match (left.as_ref(), right.as_ref()) {
        (Expr::Column(field), literal) => {
            if is_row_id_column(field) {
                return None;
            }
            projected_pushdown_literal(literal).map(|value| scan::ProjectedDocumentFilter {
                field: field.clone(),
                value,
            })
        }
        (literal, Expr::Column(field)) => {
            if is_row_id_column(field) {
                return None;
            }
            projected_pushdown_literal(literal).map(|value| scan::ProjectedDocumentFilter {
                field: field.clone(),
                value,
            })
        }
        _ => None,
    }
}

fn projected_pushdown_literal(expr: &Expr) -> Option<Value> {
    match expr {
        // Pushed-down equality compares raw JSON, which would miss rows whose
        // timestamp names the same instant in the legacy `...SSZ` form; the
        // filter operator compares those by instant instead.
        Expr::StringLiteral(value)
            if crate::types::temporal::is_canonical_timestamp_text(value) =>
        {
            None
        }
        Expr::StringLiteral(value) if is_json_shaped_string(value) => None,
        Expr::StringLiteral(value) => Some(Value::String(value.clone())),
        Expr::BoolLiteral(value) => Some(Value::Bool(*value)),
        _ => None,
    }
}

pub(super) fn column_batch_scan_filter(
    expr: &Expr,
) -> Option<crate::midge::adapter::ColumnBatchScanFilter> {
    let mut predicates = Vec::new();
    collect_column_batch_predicates(expr, &mut predicates)?;
    (!predicates.is_empty()).then_some(crate::midge::adapter::ColumnBatchScanFilter { predicates })
}

fn collect_column_batch_predicates(
    expr: &Expr,
    predicates: &mut Vec<crate::midge::adapter::ColumnBatchScanPredicate>,
) -> Option<()> {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            collect_column_batch_predicates(left, predicates)?;
            collect_column_batch_predicates(right, predicates)
        }
        Expr::Binary { left, op, right } => {
            let (field, op, value) = column_batch_binary_predicate(left, op, right)?;
            predicates.push(crate::midge::adapter::ColumnBatchScanPredicate {
                field,
                op,
                value: Some(value),
            });
            Some(())
        }
        Expr::Between {
            expr,
            low,
            high,
            negated: false,
            symmetric: false,
        } => {
            let Expr::Column(field) = expr.as_ref() else {
                return None;
            };
            if is_row_id_column(field) {
                return None;
            }
            if matches!(low.as_ref(), Expr::Null) || matches!(high.as_ref(), Expr::Null) {
                return None;
            }
            predicates.push(crate::midge::adapter::ColumnBatchScanPredicate {
                field: field.clone(),
                op: crate::midge::adapter::ColumnBatchScanOp::Gte,
                value: Some(column_batch_literal(low)?),
            });
            predicates.push(crate::midge::adapter::ColumnBatchScanPredicate {
                field: field.clone(),
                op: crate::midge::adapter::ColumnBatchScanOp::Lte,
                value: Some(column_batch_literal(high)?),
            });
            Some(())
        }
        Expr::IsNull { expr, negated } => {
            let Expr::Column(field) = expr.as_ref() else {
                return None;
            };
            if is_row_id_column(field) {
                return None;
            }
            predicates.push(crate::midge::adapter::ColumnBatchScanPredicate {
                field: field.clone(),
                op: if *negated {
                    crate::midge::adapter::ColumnBatchScanOp::IsNotNull
                } else {
                    crate::midge::adapter::ColumnBatchScanOp::IsNull
                },
                value: None,
            });
            Some(())
        }
        _ => None,
    }
}

fn column_batch_binary_predicate(
    left: &Expr,
    op: &BinaryOp,
    right: &Expr,
) -> Option<(
    String,
    crate::midge::adapter::ColumnBatchScanOp,
    serde_json::Value,
)> {
    match (left, right) {
        (Expr::Column(field), literal) if !is_row_id_column(field) => {
            let value = column_batch_literal(literal)?;
            let scan_op = column_batch_scan_op(op)?;
            (!value.is_null()).then_some((field.clone(), scan_op, value))
        }
        (literal, Expr::Column(field)) if !is_row_id_column(field) => {
            let value = column_batch_literal(literal)?;
            let scan_op = reverse_column_batch_scan_op(op)?;
            (!value.is_null()).then_some((field.clone(), scan_op, value))
        }
        _ => None,
    }
}

fn column_batch_scan_op(op: &BinaryOp) -> Option<crate::midge::adapter::ColumnBatchScanOp> {
    match op {
        BinaryOp::Eq => Some(crate::midge::adapter::ColumnBatchScanOp::Eq),
        BinaryOp::Lt => Some(crate::midge::adapter::ColumnBatchScanOp::Lt),
        BinaryOp::Lte => Some(crate::midge::adapter::ColumnBatchScanOp::Lte),
        BinaryOp::Gt => Some(crate::midge::adapter::ColumnBatchScanOp::Gt),
        BinaryOp::Gte => Some(crate::midge::adapter::ColumnBatchScanOp::Gte),
        _ => None,
    }
}

fn reverse_column_batch_scan_op(op: &BinaryOp) -> Option<crate::midge::adapter::ColumnBatchScanOp> {
    match op {
        BinaryOp::Eq => Some(crate::midge::adapter::ColumnBatchScanOp::Eq),
        BinaryOp::Lt => Some(crate::midge::adapter::ColumnBatchScanOp::Gt),
        BinaryOp::Lte => Some(crate::midge::adapter::ColumnBatchScanOp::Gte),
        BinaryOp::Gt => Some(crate::midge::adapter::ColumnBatchScanOp::Lt),
        BinaryOp::Gte => Some(crate::midge::adapter::ColumnBatchScanOp::Lte),
        _ => None,
    }
}

fn column_batch_literal(expr: &Expr) -> Option<serde_json::Value> {
    match expr {
        Expr::StringLiteral(value) if is_json_shaped_string(value) => None,
        Expr::StringLiteral(value) => Some(serde_json::Value::String(value.clone())),
        Expr::BoolLiteral(value) => Some(serde_json::Value::Bool(*value)),
        Expr::NumberLiteral(value) => {
            serde_json::Number::from_f64(*value).map(serde_json::Value::Number)
        }
        Expr::IntegerLiteral(value) => Some(serde_json::Value::Number((*value).into())),
        Expr::Null => Some(serde_json::Value::Null),
        _ => None,
    }
}

fn is_json_shaped_string(value: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(value).is_ok()
}

fn projected_scan_filter_columns(expr: &Expr) -> Option<Vec<String>> {
    let mut fields = Vec::new();
    collect_projected_scan_filter_columns(expr, &mut fields)?;
    Some(fields)
}

fn collect_projected_scan_filter_columns(expr: &Expr, fields: &mut Vec<String>) -> Option<()> {
    match expr {
        Expr::Column(name) => {
            let name_key = crate::sql::ColumnIdentifierPath::reference_field_key(name);
            if !fields.iter().any(|field| {
                crate::sql::ColumnIdentifierPath::reference_field_key(field) == name_key
            }) {
                fields.push(name.clone());
            }
            Some(())
        }
        Expr::Param(_)
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::NumericLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Null => Some(()),
        Expr::Binary {
            left, op, right, ..
        } => {
            match op {
                crate::sql::ast::BinaryOp::Eq
                | crate::sql::ast::BinaryOp::NotEq
                | crate::sql::ast::BinaryOp::IsDistinctFrom
                | crate::sql::ast::BinaryOp::IsNotDistinctFrom
                | crate::sql::ast::BinaryOp::Lt
                | crate::sql::ast::BinaryOp::Lte
                | crate::sql::ast::BinaryOp::Gt
                | crate::sql::ast::BinaryOp::Gte
                | crate::sql::ast::BinaryOp::And
                | crate::sql::ast::BinaryOp::Or
                | crate::sql::ast::BinaryOp::Like => {}
                _ => return None,
            }
            collect_projected_scan_filter_columns(left, fields)?;
            collect_projected_scan_filter_columns(right, fields)
        }
        Expr::IsNull { expr, .. }
        | Expr::TruthTest { expr, .. }
        | Expr::Not { expr }
        | Expr::Cast { expr, .. }
        | Expr::Collate { expr, .. }
        | Expr::UnaryNumeric { expr, .. }
        | Expr::IntegerNegate { expr, .. } => collect_projected_scan_filter_columns(expr, fields),
        Expr::InList { expr, values, .. } => {
            collect_projected_scan_filter_columns(expr, fields)?;
            for value in values {
                collect_projected_scan_filter_columns(value, fields)?;
            }
            Some(())
        }
        Expr::ArraySubscript { array, subscripts } => {
            collect_projected_scan_filter_columns(array, fields)?;
            for subscript in subscripts {
                match subscript {
                    crate::sql::ast::ArraySubscript::Index(index) => {
                        collect_projected_scan_filter_columns(index, fields)?;
                    }
                    crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
                        for bound in lower.iter().chain(upper.iter()) {
                            collect_projected_scan_filter_columns(bound, fields)?;
                        }
                    }
                }
            }
            Some(())
        }
        Expr::Between {
            expr, low, high, ..
        }
        | Expr::Like {
            expr,
            pattern: low,
            escape: high,
            ..
        } => {
            collect_projected_scan_filter_columns(expr, fields)?;
            collect_projected_scan_filter_columns(low, fields)?;
            collect_projected_scan_filter_columns(high, fields)
        }
        Expr::RowCompare(_)
        | Expr::Case { .. }
        | Expr::Function(_)
        | Expr::Exists(_)
        | Expr::Subquery(_) => None,
    }
}

struct ProjectedReadScan {
    batches: Vec<Vec<BatchRow>>,
    scan_timings: scan::ScanTimings,
    started: Instant,
    pushdown_filter_absent: bool,
}

fn scan_projected_read_batches(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    spec: &ProjectedFilteredReadSpec,
    plan: &LogicalPlan,
    controls: &QueryExecutionControls,
) -> Result<ProjectedReadScan, QueryError> {
    let started = Instant::now();
    let pushdown_filter = plan
        .filter
        .as_ref()
        .and_then(projected_scan_pushdown_filter);
    let column_filter = plan.filter.as_ref().and_then(column_batch_scan_filter);
    let scan_limit = projected_result_scan_limit(plan, controls, spec.scan_limit);
    let request = scan::ProjectedFilteredScanRequest {
        collection: &spec.collection,
        fields: &spec.scan_fields,
        limit: scan_limit,
        traversal: super::source::source_traversal(plan),
        document_filter: pushdown_filter.as_ref(),
        column_filter: column_filter.as_ref(),
        controls,
    };
    let (batches, scan_timings) =
        scan::scan_projected_filtered_with_timings(cassie, session, &request)?;
    let rows = batches.iter().map(Vec::len).sum::<usize>();
    cassie
        .runtime
        .record_read_path_collection_scan(&spec.collection, spec.scan_fields.len(), rows);
    ensure_query_memory_budget(controls, &batches)?;
    Ok(ProjectedReadScan {
        batches,
        scan_timings,
        started,
        pushdown_filter_absent: pushdown_filter.is_none(),
    })
}

fn slice_batches_for_plan(
    batches: Vec<Vec<BatchRow>>,
    offset: Option<i64>,
    limit: Option<i64>,
) -> Vec<Vec<BatchRow>> {
    let offset = offset.and_then(plan_bound_to_usize).unwrap_or(0);
    let limit = limit.and_then(plan_bound_to_usize);
    batch::slice_batches(batches, offset, limit)
}

fn plan_bound_to_usize(value: i64) -> Option<usize> {
    usize::try_from(value.max(0)).ok()
}

fn record_covering_index_usage(
    cassie: &Cassie,
    plan: &LogicalPlan,
    row_count: usize,
    index_usage: Option<ProjectedReadIndexUsage>,
) {
    match index_usage {
        Some(ProjectedReadIndexUsage::CoveringScalarIndex) => {
            cassie.runtime.record_covering_index_scan(row_count);
        }
        Some(ProjectedReadIndexUsage::SelectedScalarIndexFallback) => {
            cassie.runtime.record_covering_index_fallback();
        }
        None => {
            if covering_index_for_plan(cassie, plan).is_some() {
                cassie.runtime.record_covering_index_scan(row_count);
            } else if selected_scalar_index_for_plan(cassie, plan).is_some() {
                cassie.runtime.record_covering_index_fallback();
            }
        }
    }
}
