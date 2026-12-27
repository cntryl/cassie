//! Plans whose answer needs only a part of what their source gives.

use super::super::PlanExecutionEnv;
use super::{
    apply_set_operation, slice_rows, sort, source_graph_table, source_series, source_set_names,
    BatchRow, CteContext, LogicalPlan, QueryError, SourceExecutionEnv,
};
use crate::sql::ast::{Expr, SelectSet, SetOperator};

pub(super) fn try_execute(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    ctes: &mut CteContext,
    outer: Option<&BatchRow>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    if let Some(rows) = source_graph_table::try_execute_count(env, plan, outer)? {
        return Ok(Some(rows));
    }
    if let Some(rows) = source_series::try_execute_count(env, plan, ctes, outer)? {
        return Ok(Some(rows));
    }
    match &plan.set {
        Some(set) if set.operator == SetOperator::UnionAll => {
            limited_union(env, plan, set, ctes, outer)
        }
        _ => Ok(None),
    }
}

/// `UNION ALL` with a `LIMIT`. Without an `ORDER BY` a side is read only as far
/// as the limit needs. With one, each side is cut to the rows that can be part
/// of the result before the next is read.
fn limited_union(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    set: &SelectSet,
    ctes: &mut CteContext,
    outer: Option<&BatchRow>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some(limit) = plan.limit_value() else {
        return Ok(None);
    };
    if limit <= 0 {
        return Ok(Some(Vec::new()));
    }
    let needed = limit.saturating_add(plan.offset_value().unwrap_or(0).max(0));
    let ordered = !plan.order.is_empty();
    let window = |rows| slice_rows(rows, plan.offset_value(), plan.limit_value());

    let mut left = plan.clone();
    left.ctes = Vec::new();
    left.set = None;
    left.order = Vec::new();
    left.offset = None;
    left.limit = (!ordered).then_some(Expr::IntegerLiteral(needed));
    let left_env = env.plan_env();
    let mut rows = super::super::dispatch::execute_child_plan(&left_env, &left, ctes, outer)?;
    let read = i64::try_from(rows.len()).unwrap_or(i64::MAX);
    if !ordered && read >= needed {
        return Ok(Some(window(rows)));
    }
    let names = source_set_names::left_output_names(&env.phase_env(None), &left, ctes, &rows)?;
    if ordered {
        rows = first_rows(env, plan, rows, needed)?;
    }

    let mut right = super::plan_inspection::logical_plan_from_select(&set.right);
    // The planner rewrote the first side with the rest of the plan.
    crate::planner::logical::rewrite_reserved_id_references(&mut right, &env.cassie.catalog);
    if !ordered && right.limit.is_none() && right.offset.is_none() {
        right.limit = Some(Expr::IntegerLiteral(needed - read));
    }
    // It is an input, so the cap on the rows of a result does not apply to it.
    let right_controls = env.controls.for_uncapped_input();
    let right_env = PlanExecutionEnv {
        controls: &right_controls,
        ..env.plan_env()
    };
    let mut right_rows =
        super::super::dispatch::execute_child_plan(&right_env, &right, ctes, outer)?;
    if ordered
        && right_rows
            .first()
            .is_none_or(|row| row.entries().len() == names.len())
    {
        right_rows = super::source_rows::rekey_set_rows(&names, right_rows);
        right_rows = first_rows(env, plan, right_rows, needed)?;
    }
    rows = apply_set_operation(rows, right_rows, &names, set, env.controls)?;
    if ordered {
        rows = first_rows(env, plan, rows, needed)?;
    }
    Ok(Some(window(rows)))
}

/// The first `needed` of `rows` in the order of `plan`.
fn first_rows(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    rows: Vec<BatchRow>,
    needed: i64,
) -> Result<Vec<BatchRow>, QueryError> {
    let eval = sort::EvalInput {
        order: &plan.order,
        projection: &[],
        params: env.params,
        search_context: None,
        user_functions: env.user_functions,
        session: env.session,
    };
    let mut rows = sort::sort_set_rows_with_controls(rows, &eval, env.controls)?;
    rows.truncate(usize::try_from(needed).unwrap_or(usize::MAX));
    Ok(rows)
}
