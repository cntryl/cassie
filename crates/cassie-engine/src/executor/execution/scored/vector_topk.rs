use super::{
    filter, scan, value_to_vector, vector_prefilter_supported, BatchRow, Cassie, CassieSession,
    Expr, FunctionCall, FunctionMeta, HashMap, LogicalPlan, QueryError, QuerySource, SelectItem,
    SortDirection, Value,
};
use crate::embeddings::DistanceMetric;
use crate::types::DataType;
use crate::vector::text::visit_components_with_dimension;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::try_reserve_vec;

#[path = "vector_topk/candidate.rs"]
mod candidate;
#[path = "vector_topk/diagnostics.rs"]
mod diagnostics;
#[path = "vector_topk/exact.rs"]
mod exact;
#[path = "vector_topk/exact_direct.rs"]
mod exact_direct;
#[path = "vector_topk/filtered.rs"]
mod filtered;
#[path = "vector_topk/generic.rs"]
mod generic;
#[path = "vector_topk/hnsw.rs"]
mod hnsw;
#[path = "vector_topk/ivfflat.rs"]
mod ivfflat;

pub(crate) use diagnostics::install_ann_rerank_barriers;
pub(crate) use filtered::explain_filtered_strategy;
pub(crate) use generic::{
    has_vector_distance_ordering, select_exact_vector_candidates, ExactCandidateBounds,
};

pub(in crate::executor::execution) fn execute_vector_distance_top_k(
    env: &super::super::source::SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let super::super::source::SourceExecutionEnv {
        cassie,
        session,
        user_functions,
        params,
        controls,
        ..
    } = *env;
    super::super::check_timeout(controls)?;
    let Some(spec) = vector_distance_top_k_spec(plan, params, controls)? else {
        return Ok(None);
    };
    if spec.top_needed() > isize::MAX as usize {
        return Err(cassie_runtime::CassieError::ResourceLimit(
            "vector LIMIT plus OFFSET exceeds the supported window size".into(),
        )
        .into());
    }
    // A window beyond the adaptive candidate maximum is not an error for a top-k query: the
    // generic scan returns the answer, as for every other ordering.
    if spec.top_needed() > cassie.runtime.limits().adaptive_candidate_max.max(1) {
        return Ok(None);
    }
    let started_at = std::time::Instant::now();
    let schema = cassie.catalog.get_schema(&spec.collection).ok_or_else(|| {
        QueryError::General(format!("collection '{}' not found", spec.collection))
    })?;
    if spec.payload_id_column.is_some() {
        return execute_operator_vector_top_k(
            cassie,
            session,
            &schema,
            &spec,
            (plan, user_functions, params, controls),
        );
    }
    let stored_vector_field = validate_vector_top_k_dimensions(&schema, &spec)?;
    if spec.limit == 0 {
        return Ok(Some(Vec::new()));
    }

    if super::has_private_search_rows(cassie, session, &spec.collection) {
        diagnostics::record_transaction_overlay_exact_fallback(
            cassie,
            &spec,
            &stored_vector_field,
        )?;
    } else if let Some(filter_expr) = plan.filter.as_ref() {
        let request = filtered::FilteredVectorRequest {
            session,
            stored_vector_field: &stored_vector_field,
            user_functions,
            params,
            filter_expr,
            controls,
        };
        if let Some(rows) =
            filtered::execute_filtered_vector_top_k(cassie, &spec, &request, started_at)?
        {
            return Ok(Some(rows));
        }
        diagnostics::record_filtered_ann_exact_fallback(cassie, &spec, &stored_vector_field)?;
    } else {
        if let Some(rows) =
            hnsw::execute_hnsw_vector_top_k(cassie, session, &spec, &stored_vector_field, controls)?
        {
            return Ok(Some(rows));
        }
        if let Some(rows) = ivfflat::execute_ivfflat_vector_top_k(
            cassie,
            session,
            &spec,
            &stored_vector_field,
            controls,
        )? {
            return Ok(Some(rows));
        }
    }

    exact::execute_exact_vector_top_k(
        cassie,
        &spec,
        &exact::ExactVectorRequest {
            source: Some((env, &plan.source)),
            session,
            stored_vector_field: &stored_vector_field,
            user_functions,
            params,
            filter_expr: plan.filter.as_ref(),
            controls,
        },
        started_at,
    )
}

/// Serves `SELECT <column>, <vector> <-> <literal> ... ORDER BY <same> LIMIT n`
/// from an ANN index only. Without a usable index the generic scan path runs.
fn execute_operator_vector_top_k(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    schema: &cassie_catalog::CollectionSchema,
    spec: &VectorDistanceTopKSpec,
    inputs: (
        &LogicalPlan,
        &HashMap<String, FunctionMeta>,
        &[Value],
        &QueryExecutionControls,
    ),
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let (plan, user_functions, params, controls) = inputs;
    let Some(column) = spec.payload_id_column.as_ref() else {
        return Ok(None);
    };
    let column_key = crate::sql::ColumnIdentifierPath::reference_field_key(column);
    let Some(column_type) = schema
        .fields
        .iter()
        .find(|field| crate::sql::ColumnIdentifierPath::stored_field_key(&field.name) == column_key)
        .map(|field| field.data_type.clone())
    else {
        return Ok(None);
    };
    let vector_key = crate::sql::ColumnIdentifierPath::reference_field_key(&spec.vector_field);
    let Some(field) = schema.fields.iter().find(|field| {
        crate::sql::ColumnIdentifierPath::stored_field_key(&field.name) == vector_key
    }) else {
        return Ok(None);
    };
    let crate::types::DataType::Vector(Some(dimensions)) = &field.data_type else {
        return Ok(None);
    };
    if spec.query.len() != *dimensions
        || super::has_private_search_rows(cassie, session, &spec.collection)
    {
        return Ok(None);
    }
    if spec.nulls_first || matches!(spec.direction, SortDirection::Desc) {
        diagnostics::record_ann_exact_fallback(cassie, spec, &field.name, "unsupported-sort")?;
        return Ok(None);
    }
    let stored_vector_field = field.name.clone();
    let mut rows = if let Some(filter_expr) = plan.filter.as_ref() {
        let request = filtered::FilteredVectorRequest {
            session,
            stored_vector_field: &stored_vector_field,
            user_functions,
            params,
            filter_expr,
            controls,
        };
        filtered::execute_filtered_vector_top_k(cassie, spec, &request, std::time::Instant::now())?
    } else {
        hnsw::execute_hnsw_vector_top_k(cassie, session, spec, &stored_vector_field, controls)?
    };
    if rows.is_none() && plan.filter.is_none() {
        rows = ivfflat::execute_ivfflat_vector_top_k(
            cassie,
            session,
            spec,
            &stored_vector_field,
            controls,
        )?;
    }
    let Some(rows) = rows else {
        return Ok(None);
    };
    // Only scored vectors are indexed. A short page may still contain SQL
    // rows whose distance is NULL, including after an OFFSET.
    if rows.len() < spec.limit {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let (mut entries, aliases) = row.into_parts();
        let Some(id) = entries.first().and_then(|(_, value)| value.as_str()) else {
            return Ok(None);
        };
        let Some(document) = cassie.get_document_for_session(session, &spec.collection, id)? else {
            return Ok(None);
        };
        entries[0].1 = document.payload.get(column).map_or(Value::Null, |json| {
            crate::executor::scan::json_to_typed_value(json, &column_type)
        });
        out.push(BatchRow::with_aliases(entries, aliases));
    }
    Ok(Some(out))
}

/// Statement shape EXPLAIN reports for the native vector top-k path. It
/// mirrors the structural checks of `vector_distance_top_k_spec` without
/// resolving the query operand, so literal and bound queries describe alike.
pub(crate) struct VectorTopKShape {
    pub(crate) collection: String,
    pub(crate) vector_field: String,
    pub(crate) metric: DistanceMetric,
    pub(crate) ascending: bool,
    pub(crate) filtered: bool,
}

pub(crate) fn vector_top_k_shape(plan: &LogicalPlan) -> Option<VectorTopKShape> {
    if plan.command.is_some()
        || !plan.ctes.is_empty()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || plan.set.is_some()
        || plan.order.len() != 1
        || plan.limit_value().is_none()
    {
        return None;
    }
    selected_distance_shape(plan).or_else(|| generic::candidate_shape(plan))
}

/// The shape of a plan that selects a column and the distance that orders it.
fn selected_distance_shape(plan: &LogicalPlan) -> Option<VectorTopKShape> {
    if plan.projection.len() != 2 {
        return None;
    }
    let QuerySource::Collection(collection) = &plan.source else {
        return None;
    };
    let (metric, vector_field) = match (&plan.projection[0], &plan.projection[1]) {
        (SelectItem::Column { name, .. }, SelectItem::Expr { expr, .. })
            if !crate::types::row_identity::is_row_identity_column(name) =>
        {
            let (metric, field, _) = operator_metric_args(expr)?;
            (metric, field)
        }
        _ => {
            let (_, function, _) = vector_distance_projection(plan.projection.as_slice())?;
            let (field, _) = vector_distance_args(function)?;
            (DistanceMetric::L2, field)
        }
    };
    Some(VectorTopKShape {
        collection: collection.to_string(),
        vector_field: vector_field.to_owned(),
        metric,
        ascending: matches!(plan.order[0].direction, SortDirection::Asc),
        filtered: plan.filter.is_some(),
    })
}

pub(super) struct AdaptiveCandidateDecision {
    initial_budget: usize,
    feedback_budget: Option<usize>,
}

pub(super) fn adaptive_candidate_decision(
    cassie: &Cassie,
    collection: &str,
    top_needed: usize,
) -> Result<AdaptiveCandidateDecision, QueryError> {
    let limits = cassie.runtime.limits();
    let max_budget = limits.adaptive_candidate_max.max(1);
    if top_needed > max_budget {
        cassie.runtime.record_adaptive_candidate_limit_error();
        return Err(QueryError::General(format!(
            "top-k candidate requirement {top_needed} exceeds adaptive candidate max {max_budget}"
        )));
    }
    let min_budget = limits.adaptive_candidate_min.max(1).min(max_budget);
    let feedback_budget = cassie
        .runtime
        .feedback_candidate_budget(collection)
        .map(|budget| budget.min(max_budget));
    let initial_budget = top_needed
        .max(min_budget)
        .max(feedback_budget.unwrap_or_default())
        .min(max_budget);
    Ok(AdaptiveCandidateDecision {
        initial_budget,
        feedback_budget,
    })
}

pub(super) fn record_adaptive_candidate_decision(
    cassie: &Cassie,
    decision: &AdaptiveCandidateDecision,
    final_candidate_count: usize,
    result_count: usize,
) {
    let expansions = if final_candidate_count > decision.initial_budget {
        final_candidate_count
            .saturating_sub(decision.initial_budget)
            .saturating_add(decision.initial_budget - 1)
            / decision.initial_budget
    } else {
        0
    };
    let exhausted = result_count < decision.initial_budget.min(final_candidate_count);
    cassie.runtime.record_adaptive_candidate_decision(
        decision.initial_budget,
        decision.feedback_budget,
        expansions,
        final_candidate_count,
        exhausted,
    );
}

fn validate_vector_top_k_dimensions(
    schema: &cassie_catalog::CollectionSchema,
    spec: &VectorDistanceTopKSpec,
) -> Result<String, QueryError> {
    let Some(field) = schema.fields.iter().find(|field| {
        crate::sql::ColumnIdentifierPath::reference_matches_stored(&spec.vector_field, &field.name)
    }) else {
        return Err(QueryError::General(format!(
            "vector field '{}' does not exist on collection '{}'",
            spec.vector_field, spec.collection
        )));
    };
    let crate::types::DataType::Vector(Some(dimensions)) = &field.data_type else {
        return Err(QueryError::General(format!(
            "field '{}' on collection '{}' is not a vector field",
            spec.vector_field, spec.collection
        )));
    };
    if spec.query.len() != *dimensions {
        return Err(QueryError::General(format!(
            "vector_distance query for field '{}' on collection '{}' expects {} dimensions but received {}",
            spec.vector_field,
            spec.collection,
            dimensions,
            spec.query.len()
        )));
    }
    Ok(field.name.clone())
}

pub(super) struct VectorDistanceTopKSpec {
    pub(super) collection: String,
    pub(super) vector_field: String,
    pub(super) query: Vec<f32>,
    /// Distance selected by the SQL operator: `<->` L2, `<=>` cosine, `<#>`
    /// negative inner product. The `vector_distance` function is always L2.
    pub(super) metric: DistanceMetric,
    pub(super) id_column: String,
    pub(super) score_column: String,
    pub(super) direction: SortDirection,
    pub(super) nulls_first: bool,
    pub(super) limit: usize,
    pub(super) offset: usize,
    /// Set for the pgvector operator shape: the user column projected first,
    /// whose value is read from the document instead of the row identity.
    pub(super) payload_id_column: Option<String>,
    _query_memory: Option<QueryMemoryReservation>,
}

impl VectorDistanceTopKSpec {
    pub(super) fn top_needed(&self) -> usize {
        self.limit.saturating_add(self.offset).max(1)
    }

    /// Exact distance between a stored vector and the query under the
    /// operator's metric; the authoritative score for every ANN rerank.
    pub(super) fn exact_distance(&self, vector: &[f32]) -> f64 {
        match self.metric {
            DistanceMetric::L2 => crate::vector::l2_distance(vector, &self.query),
            DistanceMetric::Cosine => crate::vector::cosine_distance(vector, &self.query),
            DistanceMetric::Dot => crate::vector::dot_distance(vector, &self.query),
        }
    }

    /// A zero query ties every cosine and inner-product distance, so the
    /// ranking is decided by row identity alone and an ANN candidate set cannot
    /// reproduce it. Such queries are served by exact scoring.
    pub(super) fn is_degenerate_ann_query(&self) -> bool {
        self.metric != DistanceMetric::L2 && self.query.iter().all(|value| *value == 0.0)
    }
}

fn nulls_first(order: &crate::sql::ast::OrderExpr) -> bool {
    match order.nulls {
        Some(crate::sql::ast::NullsOrder::First) => true,
        Some(crate::sql::ast::NullsOrder::Last) => false,
        None => matches!(order.direction, SortDirection::Desc),
    }
}

fn vector_distance_top_k_spec(
    plan: &LogicalPlan,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Option<VectorDistanceTopKSpec>, QueryError> {
    if plan.command.is_some()
        || !plan.ctes.is_empty()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || plan.set.is_some()
        || plan.order.len() != 1
        || plan.projection.len() != 2
    {
        return Ok(None);
    }
    let QuerySource::Collection(collection) = &plan.source else {
        return Ok(None);
    };
    let Some(limit) = plan
        .limit_value()
        .and_then(|limit| usize::try_from(limit).ok())
    else {
        return Ok(None);
    };
    let offset = plan
        .offset_value()
        .and_then(|offset| usize::try_from(offset).ok())
        .unwrap_or(0);
    if let Some(spec) = operator_top_k_spec(plan, collection, (limit, offset), params, controls)? {
        return Ok(Some(spec));
    }
    let Some((id_column, function, score_column)) =
        vector_distance_projection(plan.projection.as_slice())
    else {
        return Ok(None);
    };
    let Some((vector_field, operand)) = vector_distance_args(function) else {
        return Ok(None);
    };
    let Some(order) = vector_order_operand(
        &plan.order[0].expr,
        Some(&score_column),
        vector_field,
        |expr| match expr {
            Expr::Function(function) if function.name.eq_ignore_ascii_case("vector_distance") => {
                vector_distance_args(function)
            }
            _ => None,
        },
    ) else {
        return Ok(None);
    };
    let Some(query) = matching_vector_query(operand, order, params, controls)? else {
        return Ok(None);
    };
    Ok(Some(VectorDistanceTopKSpec {
        collection: collection.to_string(),
        vector_field: vector_field.to_owned(),
        query: query.values,
        metric: DistanceMetric::L2,
        id_column,
        score_column,
        direction: plan.order[0].direction.clone(),
        nulls_first: false,
        limit,
        offset,
        payload_id_column: None,
        _query_memory: query.memory,
    }))
}

fn operator_top_k_spec(
    plan: &LogicalPlan,
    collection: &str,
    (limit, offset): (usize, usize),
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Option<VectorDistanceTopKSpec>, QueryError> {
    let SelectItem::Column { name, alias } = &plan.projection[0] else {
        return Ok(None);
    };
    if limit == 0 || crate::types::row_identity::is_row_identity_column(name) {
        return Ok(None);
    }
    let SelectItem::Expr {
        expr,
        alias: score_alias,
    } = &plan.projection[1]
    else {
        return Ok(None);
    };
    let Some((metric, vector_field, operand)) = operator_metric_args(expr) else {
        return Ok(None);
    };
    let Some(order) = vector_order_operand(
        &plan.order[0].expr,
        score_alias.as_deref(),
        vector_field,
        |order| {
            operator_metric_args(order)
                .filter(|(order_metric, _, _)| *order_metric == metric)
                .map(|(_, field, operand)| (field, operand))
        },
    ) else {
        return Ok(None);
    };
    let Some(query) = matching_vector_query(operand, order, params, controls)? else {
        return Ok(None);
    };
    let score_column = score_alias
        .clone()
        .unwrap_or_else(|| "?column?".to_string());
    Ok(Some(VectorDistanceTopKSpec {
        collection: collection.to_string(),
        vector_field: vector_field.to_owned(),
        query: query.values,
        metric,
        id_column: alias.clone().unwrap_or_else(|| name.clone()),
        score_column,
        direction: plan.order[0].direction.clone(),
        nulls_first: nulls_first(&plan.order[0]),
        limit,
        offset,
        payload_id_column: Some(name.clone()),
        _query_memory: query.memory,
    }))
}

fn operator_metric_args(expr: &Expr) -> Option<(DistanceMetric, &str, &Expr)> {
    use crate::sql::ast::BinaryOp;
    let Expr::Binary { left, op, right } = expr else {
        return None;
    };
    let metric = match op {
        BinaryOp::PgvectorL2 => DistanceMetric::L2,
        BinaryOp::PgvectorCosine => DistanceMetric::Cosine,
        BinaryOp::PgvectorDot => DistanceMetric::Dot,
        _ => return None,
    };
    let Expr::Column(vector_field) = left.as_ref() else {
        return None;
    };
    Some((metric, vector_field, right))
}

fn vector_distance_projection(
    projection: &[SelectItem],
) -> Option<(String, &FunctionCall, String)> {
    let SelectItem::Column {
        name,
        alias: id_alias,
    } = &projection[0]
    else {
        return None;
    };
    if !crate::types::row_identity::is_row_identity_column(name) {
        return None;
    }
    let SelectItem::Function { function, alias } = &projection[1] else {
        return None;
    };
    if !function.name.eq_ignore_ascii_case("vector_distance") {
        return None;
    }
    Some((
        id_alias.clone().unwrap_or_else(|| name.clone()),
        function,
        alias.clone().unwrap_or_else(|| function.name.clone()),
    ))
}

#[derive(Clone, Copy)]
enum VectorOrder<'a> {
    ScoreColumn,
    QueryOperand(&'a Expr),
}

fn vector_order_operand<'a>(
    order: &'a Expr,
    score_column: Option<&str>,
    vector_field: &str,
    order_args: impl FnOnce(&'a Expr) -> Option<(&'a str, &'a Expr)>,
) -> Option<VectorOrder<'a>> {
    if let Expr::Column(column) = order {
        return crate::sql::ColumnIdentifierPath::matches_stored_field(column, score_column?)
            .then_some(VectorOrder::ScoreColumn);
    }
    let (order_field, operand) = order_args(order)?;
    (order_field == vector_field).then_some(VectorOrder::QueryOperand(operand))
}

fn matching_vector_query(
    operand: &Expr,
    order: VectorOrder<'_>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Option<VectorQuery>, QueryError> {
    // Validate both explicit casts before either allocation so a failed cast
    // can keep its scalar diagnostic even when native admission is tight.
    let Some(query) = vector_query_input(operand, params, controls)? else {
        return Ok(None);
    };
    let order_query = match order {
        VectorOrder::ScoreColumn => None,
        VectorOrder::QueryOperand(operand) => {
            let Some(input) = vector_query_input(operand, params, controls)? else {
                return Ok(None);
            };
            Some(input)
        }
    };
    let Some(query) = resolve_vector_query(query, controls)? else {
        return Ok(None);
    };
    if let Some(order_query) = order_query {
        let Some(order_query) = resolve_vector_query(order_query, controls)? else {
            return Ok(None);
        };
        if order_query.values != query.values {
            return Ok(None);
        }
    }
    Ok(Some(query))
}

fn vector_distance_args(function: &FunctionCall) -> Option<(&str, &Expr)> {
    let [Expr::Column(vector_field), operand] = function.args.as_slice() else {
        return None;
    };
    Some((vector_field, operand))
}

struct VectorQuery {
    values: Vec<f32>,
    memory: Option<QueryMemoryReservation>,
}

#[derive(Clone, Copy)]
enum VectorQueryInput<'a> {
    UncastText(&'a str),
    UncastNative(&'a [f32]),
    CastText(&'a str, usize),
    CastNative(&'a [f32]),
}

fn vector_query_input<'a>(
    mut operand: &'a Expr,
    params: &'a [Value],
    controls: &QueryExecutionControls,
) -> Result<Option<VectorQueryInput<'a>>, QueryError> {
    let explicit_cast = matches!(operand, Expr::Cast { .. });
    let mut expected_dimensions = None;
    // Only vector casts preserve the operand. Enforce every fixed dimension
    // in a cast chain and leave failed casts to the generic evaluator.
    while let Expr::Cast {
        expr, data_type, ..
    } = operand
    {
        let DataType::Vector(dimensions) = data_type else {
            return Ok(None);
        };
        if let Some(dimensions) = *dimensions {
            if expected_dimensions.is_some_and(|expected| expected != dimensions) {
                return Ok(None);
            }
            expected_dimensions = Some(dimensions);
        }
        operand = expr;
    }
    let text = match operand {
        Expr::StringLiteral(query) => query,
        Expr::Param(index) => match params.get(*index) {
            Some(Value::String(query)) => query,
            Some(Value::Vector(query)) => {
                if !explicit_cast {
                    return Ok(Some(VectorQueryInput::UncastNative(&query.values)));
                }
                let dimensions = query.dimension();
                if !(1..=16_000).contains(&dimensions)
                    || expected_dimensions.is_some_and(|expected| expected != dimensions)
                    || !query.values.iter().all(|value| value.is_finite())
                {
                    return Ok(None);
                }
                return Ok(Some(VectorQueryInput::CastNative(&query.values)));
            }
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    if !explicit_cast {
        return Ok(Some(VectorQueryInput::UncastText(text)));
    }
    controls.check_interruption()?;
    let Ok(dimensions) = visit_components_with_dimension(text, expected_dimensions, |_| {}) else {
        return Ok(None);
    };
    controls.check_interruption()?;
    Ok(Some(VectorQueryInput::CastText(text, dimensions)))
}

fn resolve_vector_query(
    input: VectorQueryInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<Option<VectorQuery>, QueryError> {
    let admission = || controls.reserve_query_memory(0);
    let values = match input {
        VectorQueryInput::UncastText(text) => parse_vector_literal(text),
        VectorQueryInput::UncastNative(source) => crate::vector::finite_f32_vector(source),
        VectorQueryInput::CastText(text, dimensions) => {
            controls.check_interruption()?;
            let (mut values, memory) = try_reserve_vec(dimensions, &admission()?)?;
            if visit_components_with_dimension(text, Some(dimensions), |value| values.push(value))
                .is_err()
            {
                return Ok(None);
            }
            controls.check_interruption()?;
            return Ok(Some(VectorQuery {
                values,
                memory: Some(memory),
            }));
        }
        VectorQueryInput::CastNative(source) => {
            controls.check_interruption()?;
            let (mut values, memory) = try_reserve_vec(source.len(), &admission()?)?;
            values.extend_from_slice(source);
            return Ok(Some(VectorQuery {
                values,
                memory: Some(memory),
            }));
        }
    };
    Ok(values.map(|values| VectorQuery {
        values,
        memory: None,
    }))
}

pub(crate) fn parse_vector_literal(value: &str) -> Option<Vec<f32>> {
    let values = serde_json::from_str::<Vec<f64>>(value).ok()?;
    if values.is_empty() {
        return None;
    }
    values
        .into_iter()
        .map(crate::vector::f64_to_finite_f32)
        .collect()
}

pub(super) fn vector_from_json(value: &serde_json::Value) -> Option<Vec<f32>> {
    let values = value.as_array()?;
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        out.push(finite_f32(value.as_f64()?, "vector element").ok()?);
    }
    Some(out)
}

fn finite_f32(value: f64, context: &str) -> Result<f32, QueryError> {
    crate::vector::f64_to_finite_f32(value)
        .ok_or_else(|| QueryError::General(format!("{context} is outside f32 range")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;
    use crate::sql::ast::{CastIdentity, IdentifierPath, OrderExpr};
    use crate::types::Vector;
    use cassie_runtime::CassieError;
    use std::time::Instant;

    #[test]
    fn should_release_order_scratch_after_matching_cast_vectors() {
        // Arrange
        let distance = |operand| FunctionCall {
            name: "vector_distance".into(),
            args: vec![
                Expr::Column("embedding".into()),
                Expr::Cast {
                    expr: Box::new(operand),
                    data_type: DataType::Vector(Some(3)),
                    source_type: None,
                    identity: CastIdentity::Scalar,
                },
            ],
            ..FunctionCall::default()
        };
        let plan = LogicalPlan {
            command: None,
            source: QuerySource::Collection(
                IdentifierPath::parse("vectors").expect("relation path"),
            ),
            collection: "vectors".into(),
            ctes: vec![],
            distinct: false,
            distinct_on: vec![],
            projection: vec![
                SelectItem::Column {
                    name: "_id".into(),
                    alias: None,
                },
                SelectItem::Function {
                    function: distance(Expr::Param(0)),
                    alias: Some("score".into()),
                },
            ],
            filter: None,
            group_by: vec![],
            grouping_subtotal: false,
            having: None,
            order: vec![OrderExpr {
                expr: Expr::Function(Box::new(distance(Expr::StringLiteral("[1,0,0]".into())))),
                direction: SortDirection::Asc,
                nulls: None,
                position: None,
            }],
            limit: Some(Expr::IntegerLiteral(1)),
            offset: None,
            set: None,
        };
        let params = [Value::Vector(Vector::new(vec![1.0, 0.0, 0.0]))];
        let vector_bytes = 3 * std::mem::size_of::<f32>();
        let controls = |budget| {
            QueryExecutionControls::from_limits(
                &CassieRuntimeLimits {
                    query_memory_budget_bytes: budget,
                    ..CassieRuntimeLimits::default()
                },
                Instant::now(),
            )
        };
        let just_below = controls(2 * vector_bytes - 1);
        let exact = controls(2 * vector_bytes);
        let invalid = controls(vector_bytes - 1);
        let mut invalid_order = plan.clone();
        invalid_order.order[0].expr =
            Expr::Function(Box::new(distance(Expr::StringLiteral("[1,0]".into()))));

        // Act
        let rejected = vector_distance_top_k_spec(&plan, &params, &just_below);
        let admitted = vector_distance_top_k_spec(&plan, &params, &exact)
            .expect("admit exactly two query-vector buffers")
            .expect("select native vector top-k");
        let declined = vector_distance_top_k_spec(&invalid_order, &params, &invalid)
            .expect("leave invalid ORDER BY casts to scalar evaluation");

        // Assert
        assert!(matches!(
            rejected.map_err(CassieError::from),
            Err(CassieError::ResourceLimit(_))
        ));
        assert_eq!(just_below.current_query_memory_bytes(), 0);
        assert_eq!(exact.peak_query_memory_bytes(), 2 * vector_bytes);
        assert_eq!(exact.current_query_memory_bytes(), vector_bytes);
        assert_eq!(admitted.query, vec![1.0, 0.0, 0.0]);
        assert!(declined.is_none());
        assert_eq!(invalid.peak_query_memory_bytes(), 0);
        drop(admitted);
        assert_eq!(exact.current_query_memory_bytes(), 0);
    }
}
