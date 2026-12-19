//! Aggregate-call detection over projections and ordering expressions.

use cassie_sql::ast::{Expr, OrderExpr, SelectItem, WindowFunctionCall};
use cassie_sql::registry::functions::is_aggregate_function;

/// Yields every input expression of a window function call.
fn window_inputs<A: Clone + std::fmt::Debug>(
    function: &WindowFunctionCall<A>,
) -> impl Iterator<Item = &Expr<A>> {
    function
        .args
        .iter()
        .chain(function.filter.as_deref())
        .chain(&function.partition_by)
        .chain(function.order_by.iter().map(|order| &order.expr))
}

/// Returns true when the expression contains an aggregate function call anywhere.
#[must_use]
pub fn contains_aggregate<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    expr.any_descendant_or_self(&mut |node| {
        matches!(node, Expr::Function(function) if is_aggregate_function(&function.name))
    })
}

/// Returns true when a projection or ordering list invokes an aggregate function.
#[must_use]
pub fn projection_or_order_has_aggregate<A: Clone + std::fmt::Debug>(
    projection: &[SelectItem<A>],
    order: &[OrderExpr<A>],
) -> bool {
    projection.iter().any(|item| match item {
        SelectItem::Function { function, .. } => {
            is_aggregate_function(&function.name) || function.expressions().any(contains_aggregate)
        }
        SelectItem::Expr { expr, .. } => contains_aggregate(expr),
        SelectItem::WindowFunction { function, .. } => {
            window_inputs(function).any(contains_aggregate)
        }
        SelectItem::Wildcard | SelectItem::Column { .. } => false,
    }) || order.iter().any(|order| contains_aggregate(&order.expr))
}
