use crate::catalog::RollupMeta;
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, OrderExpr, SelectItem};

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
            let resolved = crate::executor::sort::alias_expr(&order.expr, &plan.projection)
                .unwrap_or_else(|| order.expr.clone());
            OrderExpr {
                expr: output_column(rollup, &resolved).unwrap_or(resolved),
                direction: order.direction.clone(),
                nulls: order.nulls,
            }
        })
        .collect()
}

/// Maps each matched aggregate and the computed bucket to its stored column.
pub(super) fn rollup_output_projection(rollup: &RollupMeta, plan: &LogicalPlan) -> Vec<SelectItem> {
    let mut aggregates = rollup.aggregates.iter();
    plan.projection
        .iter()
        .map(|item| {
            let source = match item {
                SelectItem::Function { function, .. }
                    if crate::sql::functions::is_aggregate_function(&function.name) =>
                {
                    // Matching admitted the same aggregate identities in this order.
                    aggregates.next().map(|aggregate| aggregate.alias.clone())
                }
                SelectItem::Function { function, .. } => {
                    bucket_column(rollup, &Expr::Function(Box::new(function.clone())))
                }
                SelectItem::Expr { expr, .. } => bucket_column(rollup, expr),
                _ => None,
            };
            source.map_or_else(
                || item.clone(),
                |name| SelectItem::Column {
                    name,
                    alias: Some(item.output_name()),
                },
            )
        })
        .collect()
}

fn bucket_column(rollup: &RollupMeta, expr: &Expr) -> Option<String> {
    (legacy_rollup_expression_key(expr) == rollup.bucket_expr).then(|| rollup.bucket_expr.clone())
}

fn output_column(rollup: &RollupMeta, expr: &Expr) -> Option<Expr> {
    if let Some(bucket) = bucket_column(rollup, expr) {
        return Some(Expr::Column(bucket));
    }
    let Expr::Function(function) = expr else {
        return None;
    };
    let signature = aggregate_signature(function);
    rollup
        .aggregates
        .iter()
        .find(|aggregate| {
            super::matching::stored_aggregate_signature(aggregate).as_ref() == Some(&signature)
        })
        .map(|aggregate| Expr::Column(aggregate.alias.clone()))
}
