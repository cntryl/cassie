use crate::catalog::RollupMeta;
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, OrderExpr, SelectItem};
use cassie_maintenance::rollups::output::{
    order_output_column, projection_output_column, AggregateColumn, OrderExpression, ProjectionItem,
};

use super::super::source::{aggregate_signature, legacy_rollup_expression_key};

/// Rewrites query ordering to the stored rollup output columns.
///
/// Rollup output rows keep the bucket under its canonical expression text and
/// each aggregate under its stored alias. The source columns those expressions
/// name are absent, so evaluating the original expressions would order by NULL.
pub(super) fn rollup_output_order(rollup: &RollupMeta, plan: &LogicalPlan) -> Vec<OrderExpr> {
    plan.order
        .iter()
        .map(|order| {
            let resolved = crate::executor::sort::key_expr(order, &plan.projection)
                .unwrap_or_else(|| order.expr.clone());
            let expression = if legacy_rollup_expression_key(&resolved) == rollup.bucket_expr {
                OrderExpression::Bucket
            } else if let Expr::Function(function) = &resolved {
                OrderExpression::Aggregate(aggregate_signature(function))
            } else {
                OrderExpression::Other
            };
            let aggregates = rollup.aggregates.iter().filter_map(|aggregate| {
                Some(AggregateColumn {
                    signature: super::matching::stored_aggregate_signature(aggregate)?,
                    alias: &aggregate.alias,
                })
            });
            let column = order_output_column(&rollup.bucket_expr, aggregates, &expression);
            OrderExpr {
                expr: column.map_or(resolved, |name| Expr::Column(name.to_owned())),
                direction: order.direction.clone(),
                nulls: order.nulls,
                position: order.position,
            }
        })
        .collect()
}

/// Maps each matched aggregate and the computed bucket to its stored column.
pub(super) fn rollup_output_projection(rollup: &RollupMeta, plan: &LogicalPlan) -> Vec<SelectItem> {
    let mut aliases = rollup
        .aggregates
        .iter()
        .map(|aggregate| aggregate.alias.as_str());
    plan.projection
        .iter()
        .map(|item| {
            let projection = match item {
                SelectItem::Function { function, .. }
                    if crate::sql::functions::is_aggregate_function(&function.name) =>
                {
                    ProjectionItem::Aggregate
                }
                SelectItem::Function { function, .. } => ProjectionItem::Bucket(
                    legacy_rollup_expression_key(&Expr::Function(Box::new(function.clone()))),
                ),
                SelectItem::Expr { expr, .. } => {
                    ProjectionItem::Bucket(legacy_rollup_expression_key(expr))
                }
                _ => ProjectionItem::Other,
            };
            let column = projection_output_column(&rollup.bucket_expr, &mut aliases, &projection);
            column.map_or_else(
                || item.clone(),
                |name| SelectItem::Column {
                    name: name.to_owned(),
                    alias: Some(item.output_name()),
                },
            )
        })
        .collect()
}
