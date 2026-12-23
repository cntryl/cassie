//! Deferred EXISTS keys use the admitted scalar sort with actual input rows.
use super::{
    chunk_rows_controlled, sort_rows_by_key, Batch, EvalInput, Expr, SortRetentionContext, Value,
};
use crate::executor::batch::BatchRow;
use crate::executor::QueryError;
use cassie_runtime::controls::QueryExecutionControls;

/// Sorts by `eval.order` as it is, so that `evaluate` gets those expressions.
/// The caller has replaced output names in them.
pub(crate) fn sort_batches_resolving(
    batches: Vec<Batch>,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
    evaluate: &dyn Fn(&BatchRow, &Expr) -> Result<Value, QueryError>,
) -> Result<Vec<Batch>, QueryError> {
    if eval.order.is_empty() {
        return Ok(batches);
    }
    let rows = super::typed::flatten(batches, controls)?;
    let retention = SortRetentionContext::default();
    let rows = sort_rows_by_key(rows, controls, &retention, |row| {
        eval.row_key_with_evaluator(row, eval.order, &retention, Some(controls), evaluate)
    })?;
    let mut output = chunk_rows_controlled(rows.into_iter(), controls)?;
    crate::executor::batch::settle(controls, &mut output, None)?;
    crate::executor::typed_batch::relational_diagnostics::publish(
        "sort",
        "scalar_expression_order",
    );
    Ok(output)
}

/// Inspect the same borrowed alias selection used by key construction.
pub(crate) fn requires_resolver(eval: &EvalInput<'_>) -> bool {
    let contains = |expr: &Expr| {
        super::filter::expression_contains_routine_subquery(expr, eval.user_functions)
            || expr.any_descendant_or_self(&mut Expr::is_subquery_node)
    };
    if eval.order.iter().any(|order| contains(&order.expr)) {
        return true;
    }
    let deferred_projection = eval.projection.iter().any(|item| match item {
        super::SelectItem::Expr { expr, .. } => contains(expr),
        super::SelectItem::Function { function, .. } => {
            super::filter::function_contains_routine_subquery(function, eval.user_functions)
        }
        _ => false,
    });
    if !deferred_projection {
        return false;
    }
    eval.order.iter().any(
        |order| match super::alias_item(&order.expr, eval.projection) {
            Some(super::SelectItem::Expr { expr, .. }) => contains(expr),
            Some(super::SelectItem::Function { function, .. }) => {
                super::filter::function_contains_routine_subquery(function, eval.user_functions)
            }
            _ => false,
        },
    )
}

#[cfg(test)]
#[path = "exists_tests.rs"]
mod tests;
