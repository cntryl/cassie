use crate::catalog::RollupMeta;
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, OrderExpr, SelectItem};
use cassie_maintenance::rollups::output::{
    order_output_columns, projection_output_columns, AggregateColumn, OrderExpression,
    ProjectionItem,
};

use super::super::source::{aggregate_signature, legacy_rollup_expression_key};

/// Rewrites query ordering to the stored rollup output columns.
///
/// Rollup output rows keep the bucket under its canonical expression text and
/// each aggregate under its stored alias. The source columns those expressions
/// name are absent, so evaluating the original expressions would order by NULL.
pub(super) fn rollup_output_order(rollup: &RollupMeta, plan: &LogicalPlan) -> Vec<OrderExpr> {
    if plan.order.is_empty() {
        return Vec::new();
    }
    let identities = plan
        .order
        .iter()
        .map(|order| {
            let resolved = crate::executor::sort::alias_expr(&order.expr, &plan.projection)
                .unwrap_or_else(|| order.expr.clone());
            let identity = if legacy_rollup_expression_key(&resolved) == rollup.bucket_expr {
                LocalOrderIdentity::Bucket
            } else if let Expr::Function(function) = &resolved {
                LocalOrderIdentity::Aggregate(aggregate_signature(function))
            } else {
                LocalOrderIdentity::Other
            };
            (resolved, identity)
        })
        .collect::<Vec<_>>();
    let has_aggregate_expression = identities
        .iter()
        .any(|(_, identity)| matches!(identity, LocalOrderIdentity::Aggregate(_)));
    let signatures = has_aggregate_expression
        .then(|| {
            rollup
                .aggregates
                .iter()
                .map(super::matching::stored_aggregate_signature)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let aggregates = rollup
        .aggregates
        .iter()
        .zip(&signatures)
        .filter_map(|(aggregate, signature)| {
            signature.as_deref().map(|signature| AggregateColumn {
                signature,
                alias: &aggregate.alias,
            })
        })
        .collect::<Vec<_>>();
    let expressions = identities
        .iter()
        .map(|(_, identity)| match identity {
            LocalOrderIdentity::Bucket => OrderExpression::Bucket,
            LocalOrderIdentity::Aggregate(signature) => {
                OrderExpression::Aggregate(signature.as_str())
            }
            LocalOrderIdentity::Other => OrderExpression::Other,
        })
        .collect::<Vec<_>>();
    let columns = order_output_columns(&rollup.bucket_expr, &aggregates, &expressions);

    plan.order
        .iter()
        .zip(identities)
        .zip(columns)
        .map(|((order, (resolved, _)), column)| OrderExpr {
            expr: column.map_or(resolved, |name| Expr::Column(name.to_owned())),
            direction: order.direction.clone(),
            nulls: order.nulls,
        })
        .collect()
}

/// Maps each matched aggregate and the computed bucket to its stored column.
pub(super) fn rollup_output_projection(rollup: &RollupMeta, plan: &LogicalPlan) -> Vec<SelectItem> {
    let identities = plan
        .projection
        .iter()
        .map(|item| match item {
            SelectItem::Function { function, .. }
                if crate::sql::functions::is_aggregate_function(&function.name) =>
            {
                LocalProjectionIdentity::Aggregate
            }
            SelectItem::Function { function, .. } => LocalProjectionIdentity::Expression(
                legacy_rollup_expression_key(&Expr::Function(Box::new(function.clone()))),
            ),
            SelectItem::Expr { expr, .. } => {
                LocalProjectionIdentity::Expression(legacy_rollup_expression_key(expr))
            }
            _ => LocalProjectionIdentity::Other,
        })
        .collect::<Vec<_>>();
    let projections = identities
        .iter()
        .map(|identity| match identity {
            LocalProjectionIdentity::Aggregate => ProjectionItem::Aggregate,
            LocalProjectionIdentity::Expression(key) => ProjectionItem::Bucket(key),
            LocalProjectionIdentity::Other => ProjectionItem::Other,
        })
        .collect::<Vec<_>>();
    let aggregate_aliases = rollup
        .aggregates
        .iter()
        .map(|aggregate| aggregate.alias.as_str())
        .collect::<Vec<_>>();
    let columns = projection_output_columns(&rollup.bucket_expr, &aggregate_aliases, &projections);

    plan.projection
        .iter()
        .zip(columns)
        .map(|(item, column)| {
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

enum LocalOrderIdentity {
    Bucket,
    Aggregate(String),
    Other,
}

enum LocalProjectionIdentity {
    Aggregate,
    Expression(String),
    Other,
}
