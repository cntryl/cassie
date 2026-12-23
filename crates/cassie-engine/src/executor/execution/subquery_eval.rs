//! Runs a scalar, array, row or quantified subquery and attaches its rows.
//!
//! Binding errors propagate, so a correlated subquery that cannot bind
//! without its outer row is retried per row by the caller. Execution errors
//! are kept in the outcome and raised only when the evaluator reaches the
//! node, which preserves PostgreSQL's lazy CASE/COALESCE behavior.
//!
//! A scalar or row subquery is bounded to two rows: the second row is only
//! needed to report the cardinality violation, so no larger result is ever
//! materialized to find it.
use std::sync::Arc;

use super::dispatch::build_exists_logical_plan;
use super::{
    execute_plan_with_outer_row, plan_execution_env_with_binding_context,
    plan_execution_env_with_parameter_oids, resolve_exists_expr, ExistsResolutionContext, Expr,
    LogicalPlan, QueryError,
};
use crate::sql::ast::{BinaryOp, SubqueryExpr, SubqueryKind, SubqueryOutcome, SubqueryRows};
use crate::sql::SubqueryExprWidthError;
use cassie_catalog::membership::MembershipIndex;
use cassie_executor::join::subquery_cardinality::{
    single_row_limit, violates_single_row, LimitBound,
};

#[cfg(test)]
#[path = "subquery_eval_tests.rs"]
mod tests;

pub(crate) use crate::sql::ast::SUBQUERY_MULTIPLE_ROWS as MULTIPLE_ROWS;

pub(super) fn resolve(
    context: &ExistsResolutionContext<'_>,
    subquery: &SubqueryExpr,
) -> Result<Expr, QueryError> {
    let mut resolved = subquery.clone();
    for operand in resolved.operands_mut() {
        *operand = resolve_exists_expr(context, operand)?;
    }
    if resolved.outcome.is_none() {
        resolved.outcome = Some(execute(context, subquery)?);
    }
    Ok(Expr::Subquery(Box::new(resolved)))
}

fn execute(
    context: &ExistsResolutionContext<'_>,
    subquery: &SubqueryExpr,
) -> Result<SubqueryOutcome, QueryError> {
    let controls = context.controls.for_uncapped_input();
    let logical = build_exists_logical_plan(context, &subquery.query)?;
    let (logical, _bound_memory) =
        if crate::sql::pagination::plan_needs_resolution(&logical, &controls)? {
            let (resolved, reservation) =
                crate::sql::pagination::resolve_plan(&logical, context.params, &controls)?;
            (resolved, Some(reservation))
        } else {
            (logical, None)
        };
    let logical = bounded(logical, &subquery.kind);
    let outer_row = context
        .outer_row
        .map(|row| super::exists_correlated::scoped_outer_row(context, &logical, row))
        .transpose()?;
    match run(context, &logical, outer_row.as_ref(), subquery, &controls) {
        Ok(mut rows) => {
            index_rows(&mut rows, subquery, context.controls)?;
            Ok(SubqueryOutcome::Rows(Arc::new(rows)))
        }
        Err(error) if is_interruption(&error) => Err(error),
        Err(error) => Ok(SubqueryOutcome::failed(error.into())),
    }
}

/// Runs `subquery` without an outer row and keeps its rows.
///
/// # Errors
/// Returns an error when the subquery fails to bind or execute.
pub(super) fn rows(
    context: &ExistsResolutionContext<'_>,
    subquery: &SubqueryExpr,
) -> Result<SubqueryRows, QueryError> {
    let controls = context.controls.for_uncapped_input();
    let logical = build_exists_logical_plan(context, &subquery.query)?;
    run(context, &logical, None, subquery, &controls)
}

fn run(
    context: &ExistsResolutionContext<'_>,
    logical: &LogicalPlan,
    outer_row: Option<&super::BatchRow>,
    subquery: &SubqueryExpr,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<SubqueryRows, QueryError> {
    let mut subquery_context = context.cte_context.copy(controls)?;
    let env = if let Some(binding_context) = context.binding_context {
        plan_execution_env_with_binding_context(
            context.cassie,
            context.session,
            binding_context,
            context.user_functions,
            context.params,
            context.parameter_type_oids,
            controls,
        )
    } else {
        plan_execution_env_with_parameter_oids(
            context.cassie,
            context.session,
            context.user_functions,
            context.params,
            context.parameter_type_oids,
            controls,
        )
    };
    let rows = execute_plan_with_outer_row(&env, logical, &mut subquery_context, outer_row)?;
    retain_rows_observing(rows, subquery, context.controls, |_, _| {})
}

fn retain_rows_observing(
    rows: Vec<super::BatchRow>,
    subquery: &SubqueryExpr,
    controls: &cassie_runtime::controls::QueryExecutionControls,
    mut observe_move: impl FnMut(usize, usize),
) -> Result<SubqueryRows, QueryError> {
    use crate::types::Value;
    use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
    use std::mem::size_of;

    let width = subquery.required_width();
    let single_row = matches!(
        subquery.kind,
        SubqueryKind::Scalar | SubqueryKind::Row { .. }
    );
    if violates_single_row(single_row, rows.len()) {
        return Err(cassie_runtime::CassieError::CardinalityViolation(MULTIPLE_ROWS.into()).into());
    }
    // The rows stay attached to the expression for every outer row that
    // evaluates it. Admit both directories and the Arc header as well as the
    // existing retained-value estimate before consuming their source owners.
    let mut bytes = add(size_of::<SubqueryRows>(), 2 * size_of::<usize>())?;
    bytes = add(bytes, mul(rows.len(), size_of::<Vec<Value>>())?)?;
    for row in &rows {
        bytes = add(bytes, mul(row.entries().len(), size_of::<Value>())?)?;
        for (_, value) in row.entries() {
            bytes = add(bytes, value_clone_bytes(value)?)?;
        }
    }
    // Declare the lease first so every partially retained directory drops first
    // on any error, including width and cancellation failures.
    let memory = controls.reserve_query_memory(bytes)?;
    let mut values = Vec::new();
    reserve_exact(&mut values, rows.len())?;
    for (row_index, row) in rows.into_iter().enumerate() {
        super::check_timeout(controls)?;
        let _query_memory = row.query_memory();
        let _operator_memory = row.operator_memory();
        let count = row.entries().len();
        let mut fields = Vec::new();
        reserve_exact(&mut fields, count)?;
        for (field_index, (_, value)) in row.into_entries().into_iter().enumerate() {
            fields.push(value);
            observe_move(row_index, field_index);
            super::check_timeout(controls)?;
        }
        if fields.len() != width {
            return Err(subquery.width_error(fields.len()).into());
        }
        values.push(fields);
    }
    Ok(SubqueryRows {
        rows: values,
        index: None,
        memory: Some(memory),
    })
}

/// Fewer rows than this are compared one by one.
const INDEXED_ROWS: usize = 9;

/// Indexes the rows that every outer row is looked up in. Without memory for
/// an index the rows are compared one by one.
fn index_rows(
    rows: &mut SubqueryRows,
    subquery: &SubqueryExpr,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(), QueryError> {
    let SubqueryKind::Quantified { op, all, .. } = &subquery.kind else {
        return Ok(());
    };
    let looks_up = matches!((op, all), (BinaryOp::Eq, false) | (BinaryOp::NotEq, true));
    let width = subquery.required_width();
    if !looks_up || rows.rows.len() < INDEXED_ROWS {
        return Ok(());
    }
    let bytes = MembershipIndex::bytes(&rows.rows, width)?;
    let admitted = rows
        .memory
        .as_mut()
        .is_some_and(|memory| memory.try_grow(bytes).is_ok());
    if admitted {
        rows.index = MembershipIndex::build(&rows.rows, width, controls)?;
    }
    Ok(())
}

fn reserve_exact<T>(values: &mut Vec<T>, count: usize) -> Result<(), QueryError> {
    values
        .try_reserve_exact(count)
        .map_err(|error| cassie_runtime::CassieError::ResourceLimit(error.to_string()))?;
    if values.capacity() > count {
        return Err(cassie_runtime::CassieError::ResourceLimit(
            "subquery directory allocation exceeded its admission".into(),
        )
        .into());
    }
    Ok(())
}

/// Keeps at most two rows of a scalar or row subquery.
fn bounded(mut logical: LogicalPlan, kind: &SubqueryKind) -> LogicalPlan {
    if !matches!(kind, SubqueryKind::Scalar | SubqueryKind::Row { .. }) {
        return logical;
    }
    let declared = match (&logical.limit, logical.limit_value()) {
        (None, _) => LimitBound::Absent,
        (Some(_), Some(limit)) => LimitBound::Known(limit),
        (Some(_), None) => LimitBound::Unknown,
    };
    if let Some(limit) = single_row_limit(declared) {
        logical.limit = Some(Expr::IntegerLiteral(limit));
    }
    logical
}

pub(super) fn is_interruption(error: &QueryError) -> bool {
    match error {
        QueryError::FloatPowerOverflow
        | QueryError::FloatPowerUnderflow
        | QueryError::SortRunWorkspaceRefused(_) => false,
        QueryError::General(message) => {
            message.eq_ignore_ascii_case("query canceled")
                || message.eq_ignore_ascii_case("query timeout exceeded")
        }
        QueryError::Cassie(error) => matches!(
            error,
            cassie_runtime::CassieError::QueryCanceled
                | cassie_runtime::CassieError::DeadlineExceeded
                | cassie_runtime::CassieError::RestDeadlineExceeded
        ),
    }
}
