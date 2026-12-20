//! PostgreSQL's `simplify_EXISTS_query`: `EXISTS` only asks whether its
//! subquery yields a row, so the target list, ordinary `GROUP BY`, `DISTINCT`,
//! `ORDER BY` and a positive constant `LIMIT` cannot change the answer and are
//! never evaluated. Subtotal grouping, aggregates, `HAVING`, window functions,
//! set operations, `OFFSET` and any other `LIMIT` can change the row count, so
//! a subquery that uses one keeps every clause.

use super::{Expr, LogicalPlan, SelectItem};
use crate::sql::ast::{OrderExpr, SelectStatement};
use cassie_executor::join::semi::{ExistsTargetFacts, LimitShape};

/// The clauses that decide whether an `EXISTS` subquery's target is relevant.
pub(super) struct ExistsClauses<'a> {
    pub(super) projection: &'a [SelectItem],
    pub(super) having: Option<&'a Expr>,
    pub(super) order: &'a [OrderExpr],
    pub(super) limit: Option<&'a Expr>,
    pub(super) offset: Option<&'a Expr>,
    has_subtotal: bool,
    pub(super) has_set: bool,
}

impl<'a> ExistsClauses<'a> {
    pub(super) fn of_plan(plan: &'a LogicalPlan) -> Self {
        Self {
            projection: &plan.projection,
            having: plan.having.as_ref(),
            order: &plan.order,
            limit: plan.limit.as_ref(),
            offset: plan.offset.as_ref(),
            has_subtotal: plan.grouping_subtotal,
            has_set: plan.set.is_some(),
        }
    }

    pub(super) fn of_select(select: &'a SelectStatement) -> Self {
        Self {
            projection: &select.projection,
            having: select.having.as_ref(),
            order: &select.order,
            limit: select.limit.as_ref(),
            offset: select.offset.as_ref(),
            has_subtotal: select.grouping_subtotal,
            has_set: select.set.is_some(),
        }
    }

    /// Returns whether only row existence matters, so the target list and the
    /// clauses that depend on it can be discarded.
    pub(super) fn target_is_irrelevant(&self) -> bool {
        let mut facts = ExistsTargetFacts::plain().with_limit(limit_shape(self.limit));
        if self.has_subtotal {
            facts = facts.with_grouping_subtotal();
        }
        if self.has_set {
            facts = facts.with_set_operation();
        }
        if self.having.is_some() {
            facts = facts.with_having();
        }
        if self.offset.is_some() {
            facts = facts.with_offset();
        }
        if self.projection.iter().any(item_changes_row_count) {
            facts = facts.with_projection_changes_row_count();
        }
        if self
            .order
            .iter()
            .any(|order| crate::sql::functions::contains_aggregate(&order.expr))
        {
            facts = facts.with_order_has_aggregate();
        }
        facts.target_is_irrelevant()
    }
}

fn limit_shape(limit: Option<&Expr>) -> LimitShape {
    match limit {
        None => LimitShape::Absent,
        Some(Expr::Null) => LimitShape::Null,
        Some(Expr::IntegerLiteral(value)) => LimitShape::Integer(*value),
        Some(_) => LimitShape::Other,
    }
}

fn item_changes_row_count(item: &SelectItem) -> bool {
    match item {
        SelectItem::Wildcard | SelectItem::Column { .. } => false,
        SelectItem::WindowFunction { .. } => true,
        SelectItem::Function { function, .. } => {
            crate::sql::functions::is_aggregate_function(&function.name)
                || function
                    .args
                    .iter()
                    .any(crate::sql::functions::contains_aggregate)
        }
        SelectItem::Expr { expr, .. } => crate::sql::functions::contains_aggregate(expr),
    }
}

/// Discards the clauses an `EXISTS` subquery cannot observe and bounds it to
/// the single row that answers it.
pub(super) fn bounded_exists_logical(mut logical: LogicalPlan) -> LogicalPlan {
    if ExistsClauses::of_plan(&logical).target_is_irrelevant() {
        // Plain column reads cannot fail, so they keep their existing read
        // shape; any computed target is replaced instead of evaluated.
        if !logical
            .projection
            .iter()
            .all(|item| matches!(item, SelectItem::Wildcard | SelectItem::Column { .. }))
        {
            logical.projection = vec![SelectItem::Expr {
                expr: Expr::IntegerLiteral(1),
                alias: None,
            }];
        }
        logical.group_by.clear();
        logical.distinct = false;
        logical.distinct_on.clear();
        logical.order.clear();
        logical.limit = None;
    }
    logical.limit = Some(Expr::IntegerLiteral(
        logical
            .limit_value()
            .map_or(1, |limit| i64::from(limit > 0)),
    ));
    logical
}
