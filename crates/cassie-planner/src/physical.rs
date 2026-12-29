use crate::logical::LogicalPlan;
use aggregate_detection::projection_or_order_has_aggregate;
use cassie_core::catalog::declarations::IndexKind;
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;
use cassie_sql::ast::{
    BinaryOp, Expr, FunctionCall, JoinKind, QuerySource, SelectItem, WindowFunctionCall,
};
use cassie_sql::catalog_declarations::IndexMeta;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::hash::BuildHasher;

mod adaptive;
mod aggregate_accel;
mod aggregate_detection;
mod column_batches;
mod cost;
mod feature_flags;
mod index_conditions;
mod index_selection;
mod join_paths;
mod numeric_comparison;
pub mod partial_index;
mod read_paths;
mod scalar_paths;
mod source_identity;
mod state;
mod statistics;
mod time_series;

pub use adaptive::select_adaptive_read_operator;
pub use adaptive::{
    AdaptiveExecutionLimits, AdaptivePlanDiagnostics, OperatorFeedbackPlanDiagnostics,
};
use aggregate_accel::plan_supports_aggregate_acceleration;
use column_batches::column_batch_index;
use feature_flags::{
    function_uses_fulltext, function_uses_vector, plan_expressions, plan_uses_fulltext,
    plan_uses_vector,
};
pub use index_conditions::{conditions, conditions_on_index, is_comparison, Condition};
pub use index_selection::{read_operator_selection, ReadOperatorCandidate, ReadOperatorSelection};
pub use scalar_paths::{
    scalar_index_plan_shape, ScalarIndexNullKeys, ScalarIndexPlanPath, ScalarIndexPlanShape,
};
pub use state::{
    EarlyStopMode, PaginationStrategy, PhysicalAggregatePlan, PhysicalJoinPlan,
    PhysicalJoinProperties, PhysicalPlan, PhysicalProjectionPlan, PhysicalReadPlan,
    PhysicalTopKPlan, PhysicalVectorizedJoinPlan, PlanEstimates, PlanOutputMemo, ProjectionShape,
    ReadAccessPath, TopKMode,
};
pub use statistics::PlannedStatistics;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Operator {
    Scan,
    Filter,
    Project,
    Sort,
    Limit,
    Offset,
    VectorSearch,
    FullTextSearch,
    Join,
    Aggregate,
    Distinct,
    SetOperation,
}

#[must_use]
pub fn build<A: Clone + std::fmt::Debug, Schema>(plan: LogicalPlan<A>) -> PhysicalPlan<A, Schema> {
    let cardinality_stats = std::collections::HashMap::<String, CollectionCardinalityStats>::new();
    build_with_indexes(plan, &[], &cardinality_stats)
}

/// Builds a physical plan without column nullability facts.
///
/// Every column is treated as nullable, so scalar-index paths that would need
/// a NOT NULL key column to stay complete are declined.
#[must_use]
pub fn build_with_indexes<S: BuildHasher, A: Clone + std::fmt::Debug, Schema>(
    plan: LogicalPlan<A>,
    indexes: &[IndexMeta],
    cardinality_stats: &std::collections::HashMap<String, CollectionCardinalityStats, S>,
) -> PhysicalPlan<A, Schema> {
    build_with_indexes_and_not_null_fields(plan, indexes, &BTreeSet::new(), cardinality_stats)
}

/// Builds a physical plan using the source relation's NOT NULL columns.
///
/// `not_null_fields` holds lowercase names of columns that can never store
/// NULL. Scalar indexes do not store NULL keys, so these facts decide whether
/// ordered or partially constrained index scans return every matching row.
#[must_use]
pub fn build_with_indexes_and_not_null_fields<
    S: BuildHasher,
    A: Clone + std::fmt::Debug,
    Schema,
>(
    plan: LogicalPlan<A>,
    indexes: &[IndexMeta],
    not_null_fields: &BTreeSet<String>,
    cardinality_stats: &std::collections::HashMap<String, CollectionCardinalityStats, S>,
) -> PhysicalPlan<A, Schema> {
    let selected_index =
        index_selection::base_selected_index(&plan, indexes, not_null_fields, cardinality_stats);
    build_with_selection(
        plan,
        indexes,
        not_null_fields,
        cardinality_stats,
        selected_index,
        OperatorFeedbackPlanDiagnostics::default(),
        AdaptivePlanDiagnostics::default(),
    )
}

pub fn build_with_selection<S: BuildHasher, A: Clone + std::fmt::Debug, Schema>(
    plan: LogicalPlan<A>,
    indexes: &[IndexMeta],
    not_null_fields: &BTreeSet<String>,
    cardinality_stats: &std::collections::HashMap<String, CollectionCardinalityStats, S>,
    selected_index: Option<String>,
    operator_feedback: OperatorFeedbackPlanDiagnostics,
    adaptive_plan: AdaptivePlanDiagnostics,
) -> PhysicalPlan<A, Schema> {
    if plan.command.is_some() {
        return command_physical_plan(plan, operator_feedback, adaptive_plan);
    }

    let read = read_plan(&plan, indexes, not_null_fields, selected_index);
    let top_k = top_k_plan(&plan, &read.access_path);
    let join = join_plan(&plan);
    let aggregate = aggregate_plan(&plan, indexes);
    let projection = PhysicalProjectionPlan {
        shape: read_paths::determine_projection_shape(&plan),
    };
    let operators = physical_operators(&plan);
    let estimates =
        PlanEstimates::from_plan(&plan, read.selected_index.as_deref(), cardinality_stats);
    let statistics = PlannedStatistics::of_plan(&plan, cardinality_stats);

    query_physical_plan(QueryPhysicalPlanInput {
        plan,
        operators,
        estimates,
        statistics,
        operator_feedback,
        adaptive_plan,
        read,
        top_k,
        join,
        aggregate,
        projection,
    })
}

fn command_physical_plan<A: Clone + std::fmt::Debug, Schema>(
    plan: LogicalPlan<A>,
    operator_feedback: OperatorFeedbackPlanDiagnostics,
    adaptive_plan: AdaptivePlanDiagnostics,
) -> PhysicalPlan<A, Schema> {
    PhysicalPlan {
        collection: plan.collection.clone(),
        operators: Vec::new(),
        logical: plan,
        collection_schema: None,
        estimates: PlanEstimates::default(),
        statistics: Vec::new(),
        operator_feedback,
        adaptive_plan,
        read: PhysicalReadPlan {
            access_path_reason: "command-path".to_string(),
            fallback_reason: Some("command".to_string()),
            ..PhysicalReadPlan::default()
        },
        top_k: PhysicalTopKPlan::default(),
        join: PhysicalJoinPlan::default(),
        aggregate: PhysicalAggregatePlan::default(),
        projection: PhysicalProjectionPlan::default(),
        output_memo: PlanOutputMemo::default(),
        wire_output_memo: PlanOutputMemo::default(),
        result_cache_memo: PlanOutputMemo::default(),
        execution_memo: PlanOutputMemo::default(),
    }
}

fn read_plan<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    indexes: &[IndexMeta],
    not_null_fields: &BTreeSet<String>,
    selected_index: Option<String>,
) -> PhysicalReadPlan {
    let projected_scan_fields = projected_scan_fields(plan).unwrap_or_default();
    let scalar_shape =
        selected_scalar_index_shape(plan, indexes, not_null_fields, selected_index.as_deref());
    let access_path = read_paths::determine_read_access_path(
        plan,
        indexes,
        not_null_fields,
        selected_index.as_deref(),
    );
    let pagination_strategy = read_paths::determine_pagination_strategy(plan, &access_path);
    let top_k_mode = read_paths::determine_top_k_mode(plan, &access_path);

    PhysicalReadPlan {
        predicate_pushdown: plan_supports_predicate_pushdown(plan),
        scan_limit: scan_limit(plan, &projected_scan_fields),
        covered_index: covered_index(plan, indexes, selected_index.as_deref()),
        column_batch_index: column_batch_index(plan, indexes),
        access_path_reason: read_paths::read_access_path_reason(plan, &access_path),
        fallback_reason: read_paths::read_access_path_fallback_reason(
            plan,
            &access_path,
            selected_index.as_deref(),
        ),
        early_stop: read_paths::determine_early_stop(
            plan,
            &access_path,
            &pagination_strategy,
            &top_k_mode,
            scalar_shape.as_ref(),
        ),
        projected_scan_fields,
        selected_index,
        access_path,
        pagination_strategy,
    }
}

fn selected_scalar_index_shape<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    indexes: &[IndexMeta],
    not_null_fields: &BTreeSet<String>,
    selected_index: Option<&str>,
) -> Option<ScalarIndexPlanShape> {
    selected_index
        .and_then(|name| indexes.iter().find(|index| index.name == name))
        .and_then(|index| scalar_index_plan_shape(plan, index, not_null_fields))
}

fn covered_index<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    indexes: &[IndexMeta],
    selected_index: Option<&str>,
) -> bool {
    let covered_index = selected_index
        .and_then(|name| indexes.iter().find(|index| index.name == name))
        .is_some_and(|index| plan_is_covered_by_index(plan, index));
    covered_index
}

fn top_k_plan<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    access_path: &ReadAccessPath,
) -> PhysicalTopKPlan {
    let limit = top_k_limit(plan);
    PhysicalTopKPlan {
        enabled: limit.is_some(),
        limit,
        mode: read_paths::determine_top_k_mode(plan, access_path),
    }
}

fn join_plan<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> PhysicalJoinPlan {
    let strategy = join_paths::join_strategy(plan);
    PhysicalJoinPlan {
        enumeration: crate::optimizer::join_enumeration(&plan.source).to_string(),
        order: crate::optimizer::join_order(&plan.source),
        legality_barriers: crate::optimizer::join_legality_barriers(&plan.source),
        properties: join_properties(plan),
        keys: join_paths::join_keys(plan),
        sort_required: join_paths::join_sort_required(plan, strategy.as_deref()),
        fallback_reason: join_paths::join_fallback_reason(plan, strategy.as_deref()),
        vectorized: PhysicalVectorizedJoinPlan {
            candidate: join_paths::vectorized_join_candidate(plan),
            fallback_reason: join_paths::vectorized_join_fallback_reason(plan),
        },
        strategy,
    }
}

fn join_properties<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> PhysicalJoinProperties {
    let parameterized = crate::optimizer::join_is_parameterized(&plan.source);
    PhysicalJoinProperties {
        required_columns: crate::optimizer::join_required_columns(&plan.source),
        required_ordering: plan
            .order
            .iter()
            .map(|order| {
                let expression = match &order.expr {
                    Expr::Column(column) => column.clone(),
                    other => format!("{other:?}"),
                };
                let direction = match order.direction {
                    cassie_sql::ast::SortDirection::Asc => "asc",
                    cassie_sql::ast::SortDirection::Desc => "desc",
                };
                format!("{expression}:{direction}")
            })
            .collect(),
        parameterized,
        rewindable: !parameterized,
        bounded: plan.limit_value().is_some(),
        memory_bound: "accounted_query_budget".to_string(),
    }
}

fn aggregate_plan<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    indexes: &[IndexMeta],
) -> PhysicalAggregatePlan {
    PhysicalAggregatePlan {
        parallel_candidate: plan_supports_parallel_aggregation(plan),
        acceleration: plan_supports_aggregate_acceleration(plan, indexes),
    }
}

fn physical_operators<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> Vec<Operator> {
    let mut operators = vec![Operator::Scan];
    if source_contains_join(&plan.source) {
        operators.push(Operator::Join);
    }
    if plan_uses_fulltext(plan) {
        operators.push(Operator::FullTextSearch);
    }
    if plan_uses_vector(plan) {
        operators.push(Operator::VectorSearch);
    }
    if plan.filter.is_some() {
        operators.push(Operator::Filter);
    }
    if plan_uses_aggregate(plan) {
        operators.push(Operator::Aggregate);
    }
    if plan.distinct || !plan.distinct_on.is_empty() {
        operators.push(Operator::Distinct);
    }
    if plan.set.is_some() {
        operators.push(Operator::SetOperation);
    }
    if !plan.order.is_empty() {
        operators.push(Operator::Sort);
    }
    if !plan.projection.is_empty() {
        operators.push(Operator::Project);
    }
    if plan.offset_value().is_some() {
        operators.push(Operator::Offset);
    }
    if plan.limit_value().is_some() {
        operators.push(Operator::Limit);
    }
    operators
}

struct QueryPhysicalPlanInput<A> {
    plan: LogicalPlan<A>,
    operators: Vec<Operator>,
    estimates: PlanEstimates,
    statistics: Vec<PlannedStatistics>,
    operator_feedback: OperatorFeedbackPlanDiagnostics,
    adaptive_plan: AdaptivePlanDiagnostics,
    read: PhysicalReadPlan,
    top_k: PhysicalTopKPlan,
    join: PhysicalJoinPlan,
    aggregate: PhysicalAggregatePlan,
    projection: PhysicalProjectionPlan,
}

fn query_physical_plan<A: Clone + std::fmt::Debug, Schema>(
    input: QueryPhysicalPlanInput<A>,
) -> PhysicalPlan<A, Schema> {
    PhysicalPlan {
        collection: input.plan.collection.clone(),
        operators: input.operators,
        logical: input.plan,
        collection_schema: None,
        estimates: input.estimates,
        statistics: input.statistics,
        operator_feedback: input.operator_feedback,
        adaptive_plan: input.adaptive_plan,
        read: input.read,
        top_k: input.top_k,
        join: input.join,
        aggregate: input.aggregate,
        projection: input.projection,
        output_memo: PlanOutputMemo::default(),
        wire_output_memo: PlanOutputMemo::default(),
        result_cache_memo: PlanOutputMemo::default(),
        execution_memo: PlanOutputMemo::default(),
    }
}

pub(super) fn is_equi_join_predicate<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    numeric_comparison::equality_columns(expr).is_some()
}

fn top_k_limit<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> Option<usize> {
    if plan.order.is_empty() || plan.limit_value().is_none() {
        return None;
    }
    let limit = usize::try_from(plan.limit_value()?.max(0)).ok()?;
    let offset = usize::try_from(plan.offset_value().unwrap_or(0).max(0)).ok()?;
    limit.checked_add(offset)
}

#[must_use]
pub fn plan_is_covered_by_index<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    index: &IndexMeta,
) -> bool {
    let access_plan = partial_index::access_plan(plan, index);
    let plan = access_plan.as_ref();
    if plan.command.is_some()
        || !plan.ctes.is_empty()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || plan.set.is_some()
        || source_contains_join(&plan.source)
    {
        return false;
    }

    if plan
        .filter
        .as_ref()
        .is_some_and(|filter| !filter_supports_covering_index(filter))
    {
        return false;
    }
    let covered_fields = index
        .normalized_fields()
        .into_iter()
        .chain(index.normalized_include_fields())
        .map(|field| cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(&field))
        .collect::<BTreeSet<_>>();
    let mut needed_fields = BTreeSet::new();

    for item in &plan.projection {
        match item {
            SelectItem::Column { name, .. } if is_row_id_column(name) => {}
            SelectItem::Column { name, .. } => {
                needed_fields.insert(
                    cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(name),
                );
            }
            _ => return false,
        }
    }
    for expr in plan_expressions(plan) {
        collect_expr_column_refs(expr, &mut needed_fields);
    }
    needed_fields
        .into_iter()
        .all(|field| covered_fields.contains(&field))
}

fn filter_supports_covering_index<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => filter_supports_covering_index(left) && filter_supports_covering_index(right),
        Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => matches!(
            (left.as_ref(), right.as_ref()),
            (
                Expr::Column(_),
                Expr::StringLiteral(_)
                    | Expr::NumberLiteral(_)
                    | Expr::IntegerLiteral(_)
                    | Expr::BoolLiteral(_)
                    | Expr::Null
                    | Expr::Param(_)
            ) | (
                Expr::StringLiteral(_)
                    | Expr::NumberLiteral(_)
                    | Expr::IntegerLiteral(_)
                    | Expr::BoolLiteral(_)
                    | Expr::Null
                    | Expr::Param(_),
                Expr::Column(_)
            )
        ),
        _ => false,
    }
}

fn collect_expr_column_refs<A: Clone + std::fmt::Debug>(
    expr: &Expr<A>,
    fields: &mut BTreeSet<String>,
) {
    if let Expr::Column(name) = expr {
        if !is_row_id_column(name) {
            fields.insert(
                cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(name),
            );
        }
    }
    expr.for_each_child(|child| collect_expr_column_refs(child, fields));
}

fn equality_filter_fields<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> BTreeSet<String> {
    let mut fields = BTreeSet::new();
    collect_equality_filter_fields(expr, &mut fields);
    fields
}

fn equality_filter_expressions<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> BTreeSet<String> {
    let mut expressions = BTreeSet::new();
    collect_equality_filter_expressions(expr, &mut expressions);
    expressions
}

fn collect_equality_filter_expressions<A: Clone + std::fmt::Debug>(
    expr: &Expr<A>,
    expressions: &mut BTreeSet<String>,
) {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            collect_equality_filter_expressions(left, expressions);
            collect_equality_filter_expressions(right, expressions);
        }
        Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => {
            if expr_has_column(left)
                && !matches!(left.as_ref(), Expr::Column(_))
                && expr_is_constant(right)
            {
                if let Ok(serialized) = serde_json::to_string(left.as_ref()) {
                    expressions.insert(serialized);
                }
            }
            if expr_has_column(right)
                && !matches!(right.as_ref(), Expr::Column(_))
                && expr_is_constant(left)
            {
                if let Ok(serialized) = serde_json::to_string(right.as_ref()) {
                    expressions.insert(serialized);
                }
            }
        }
        _ => {}
    }
}

fn expr_is_constant<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    match expr {
        Expr::Column(_) | Expr::Exists(_) | Expr::Subquery(_) => false,
        _ => expr.all_children(expr_is_constant),
    }
}

fn expr_has_column<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    matches!(expr, Expr::Column(_)) || expr.any_child(expr_has_column)
}

fn collect_equality_filter_fields<A: Clone + std::fmt::Debug>(
    expr: &Expr<A>,
    fields: &mut BTreeSet<String>,
) {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            collect_equality_filter_fields(left, fields);
            collect_equality_filter_fields(right, fields);
        }
        Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => match (left.as_ref(), right.as_ref()) {
            (Expr::Column(field), value) | (value, Expr::Column(field))
                if !matches!(value, Expr::Column(_)) =>
            {
                fields.insert(
                    cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(field),
                );
            }
            _ => {}
        },
        _ => {}
    }
}

fn scan_limit<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    projected_scan_fields: &[String],
) -> Option<usize> {
    if projected_scan_fields.is_empty() || plan.filter.is_some() || !plan.order.is_empty() {
        return None;
    }
    let limit = plan.limit_value()?;
    let limit = usize::try_from(limit.max(0)).ok()?;
    let offset = usize::try_from(plan.offset_value().unwrap_or(0).max(0)).ok()?;
    limit.checked_add(offset)
}

fn plan_supports_predicate_pushdown<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> bool {
    if plan.command.is_some()
        || !plan.ctes.is_empty()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || plan.set.is_some()
        || !plan.order.is_empty()
    {
        return false;
    }

    if source_identity::physical_collection(&plan.source).is_none() {
        return false;
    }
    if plan.projection.is_empty()
        || !plan
            .projection
            .iter()
            .all(|item| matches!(item, SelectItem::Column { .. }))
    {
        return false;
    }
    plan.filter
        .as_ref()
        .is_some_and(filter_supports_predicate_pushdown)
}

fn projected_scan_fields<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> Option<Vec<String>> {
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

    source_identity::physical_collection(&plan.source)?;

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

    let filter_columns = match plan.filter.as_ref() {
        Some(filter) => projected_filter_columns(filter)?,
        None => Vec::new(),
    };
    let order_columns = projected_order_columns(plan)?;

    let mut fields = Vec::new();
    for column in projection_columns
        .into_iter()
        .chain(filter_columns)
        .chain(order_columns)
    {
        let column =
            cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(&column);
        if is_row_id_column(&column) || fields.iter().any(|field: &String| field == &column) {
            continue;
        }
        fields.push(column);
    }
    Some(fields)
}

fn projected_order_columns<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
) -> Option<Vec<String>> {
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

fn projected_filter_columns<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> Option<Vec<String>> {
    let mut fields = Vec::new();
    collect_projected_filter_columns(expr, &mut fields)?;
    Some(fields)
}

fn collect_projected_filter_columns<A: Clone + std::fmt::Debug>(
    expr: &Expr<A>,
    fields: &mut Vec<String>,
) -> Option<()> {
    match expr {
        Expr::Column(name) => {
            if !fields.iter().any(|field| field == name) {
                fields.push(name.clone());
            }
            return Some(());
        }
        Expr::Binary { op, .. } => match op {
            BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::IsDistinctFrom
            | BinaryOp::IsNotDistinctFrom
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
            | BinaryOp::And
            | BinaryOp::Or
            | BinaryOp::Like => {}
            _ => return None,
        },
        Expr::Case { .. } | Expr::Function(_) | Expr::Exists(_) | Expr::Subquery(_) => return None,
        _ => {}
    }
    expr.try_visit_children(|child| collect_projected_filter_columns(child, fields).ok_or(()))
        .ok()
}

fn filter_supports_predicate_pushdown<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = expr
    else {
        return false;
    };

    match (left.as_ref(), right.as_ref()) {
        (Expr::Column(field), literal) | (literal, Expr::Column(field)) => {
            !is_row_id_column(field) && expr_is_pushdown_literal(literal)
        }
        _ => false,
    }
}

fn expr_is_pushdown_literal<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    matches!(
        expr,
        Expr::StringLiteral(_) | Expr::BoolLiteral(_) | Expr::Null
    )
}

// `_id` is the only name that unconditionally means Cassie's reserved
// internal document identity here. A bare `id` reference only ever reaches
// physical planning as `_id` when the target schema has no `id` field of
// its own: `crate::logical::rewrite_reserved_id_references`
// rewrites it at the logical-plan level before physical planning runs, so
// by the time this function is consulted, `id` has already become an
// ordinary column name whenever it needs to be. Shared with execution so a
// query never takes one path in planning and another in execution.
use cassie_core::types::row_identity::is_row_identity_column as is_row_id_column;

fn source_contains_join<A: Clone + std::fmt::Debug>(source: &QuerySource<A>) -> bool {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_contains_join(source)
        }
        QuerySource::Join { .. } => true,
        QuerySource::Subquery { select, .. } => source_contains_join(&select.source),
        QuerySource::Collection(_)
        | QuerySource::Cte(_)
        | QuerySource::TableFunction { .. }
        | QuerySource::Values { .. }
        | QuerySource::SingleRow => false,
    }
}

fn plan_uses_aggregate<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> bool {
    !plan.group_by.is_empty()
        || plan.having.is_some()
        || projection_or_order_has_aggregate(&plan.projection, &plan.order)
}

fn plan_supports_parallel_aggregation<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> bool {
    plan_uses_aggregate(plan)
        && !plan.grouping_subtotal
        && !plan.distinct
        && plan.distinct_on.is_empty()
        && plan.set.is_none()
        && !plan
            .projection
            .iter()
            .any(|item| matches!(item, SelectItem::WindowFunction { .. }))
        && aggregate_functions_supported(plan)
        && plan_expressions(plan).all(expr_supports_parallel_aggregation)
}

fn aggregate_functions_supported<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> bool {
    plan.projection
        .iter()
        .filter_map(|item| match item {
            SelectItem::Function { function, .. } => Some(function),
            _ => None,
        })
        .chain(plan.having.iter().flat_map(aggregate_functions_in_expr))
        .chain(
            plan.order
                .iter()
                .flat_map(|order| aggregate_functions_in_expr(&order.expr)),
        )
        .all(aggregate_function_supports_parallel)
}

fn aggregate_function_supports_parallel<A: Clone + std::fmt::Debug>(
    function: &FunctionCall<A>,
) -> bool {
    use cassie_sql::registry::functions::FunctionId;

    if function.is_distinct() || !function.order_by.is_empty() {
        return false;
    }
    cassie_sql::registry::functions::function(&function.name).is_some_and(|metadata| {
        matches!(
            metadata.id,
            FunctionId::Count
                | FunctionId::Sum
                | FunctionId::Avg
                | FunctionId::Min
                | FunctionId::Max
                | FunctionId::BoolAnd
                | FunctionId::BoolOr
                | FunctionId::VarPop
                | FunctionId::VarSamp
                | FunctionId::Variance
                | FunctionId::StddevPop
                | FunctionId::StddevSamp
                | FunctionId::Stddev
        )
    })
}

fn aggregate_functions_in_expr<A: Clone + std::fmt::Debug>(
    expr: &Expr<A>,
) -> Vec<&FunctionCall<A>> {
    let mut functions = Vec::new();
    collect_aggregate_functions(expr, &mut functions);
    functions
}

fn collect_aggregate_functions<'a, A: Clone + std::fmt::Debug>(
    expr: &'a Expr<A>,
    functions: &mut Vec<&'a FunctionCall<A>>,
) {
    if let Expr::Function(function) = expr {
        if cassie_sql::registry::functions::is_aggregate_function(&function.name) {
            functions.push(function);
        }
    }
    expr.for_each_child(|child| collect_aggregate_functions(child, functions));
}

fn expr_supports_parallel_aggregation<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    match expr {
        Expr::Exists(_) | Expr::Subquery(_) => return false,
        Expr::Function(function) => {
            let name = function.name.to_ascii_lowercase();
            let supported =
                if cassie_sql::registry::functions::is_aggregate_function(&function.name) {
                    aggregate_function_supports_parallel(function)
                } else {
                    !function_uses_fulltext(function)
                        && !function_uses_vector(function)
                        && !matches!(name.as_str(), "hybrid_score" | "vector_score")
                };
            if !supported {
                return false;
            }
        }
        _ => {}
    }
    expr.all_children(expr_supports_parallel_aggregation)
}

#[cfg(test)]
mod aggregate_modifier_tests {
    use super::*;

    #[test]
    fn should_preserve_global_aggregate_state_given_distinct_or_order_when_parallel_eligibility_is_selected(
    ) {
        // Arrange
        let cases = [
            ("SUM(n)", true),
            ("SUM(ALL n)", true),
            ("SUM(n) FILTER (WHERE flag)", true),
            ("BOOL_AND(flag) FILTER (WHERE included)", true),
            ("SUM(DISTINCT n)", false),
            ("SUM(n ORDER BY key)", false),
            ("BOOL_OR(DISTINCT flag) FILTER (WHERE included)", false),
        ];

        // Act
        let candidates = cases.map(|(call, expected)| {
            let parsed = cassie_sql::parse_statement(&format!("SELECT {call} FROM records"))
                .expect("aggregate syntax");
            let cassie_sql::ast::QueryStatement::Select(query) = parsed.statement else {
                panic!("SELECT statement");
            };
            let SelectItem::Function { function, .. } = &query.projection[0] else {
                panic!("aggregate projection");
            };
            (aggregate_function_supports_parallel(function), expected)
        });

        // Assert
        for (candidate, expected) in candidates {
            assert_eq!(candidate, expected);
        }
    }
}
