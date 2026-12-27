//! How many rows of a recursion the query around it reads. `LIMIT` ends the
//! recursion once they are there, as in `PostgreSQL`, so that a recursion without an
//! end of its own can run.

use super::{execute_cte_plan, CteContext, PlanExecutionEnv, QueryError};
use crate::executor::batch::BatchRow;
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{CommonTableExpression, Expr, QuerySource, SelectItem};

pub(in crate::executor::execution) struct RowTarget {
    missing: usize,
    /// Returns a row for each working row that the filter of the query keeps.
    filtered: Option<LogicalPlan>,
}

impl RowTarget {
    /// The target of the only definition `cte` of `plan`. `None` when the plan
    /// needs every row, or when it is not certain that it does not.
    pub(in crate::executor::execution) fn of(
        plan: &LogicalPlan,
        cte: &CommonTableExpression,
    ) -> Option<Self> {
        let reads_all = plan.ctes.len() != 1
            || plan.command.is_some()
            || plan.set.is_some()
            || plan.distinct
            || !plan.distinct_on.is_empty()
            || !plan.group_by.is_empty()
            || plan.having.is_some()
            || !plan.order.is_empty()
            || cte.search.is_some()
            || cte.cycle.is_some();
        if reads_all || !reads_only(&plan.source, &cte.name) {
            return None;
        }
        // Each row read has to give one row of the result.
        if !plan.projection.iter().all(keeps_row) || !plan.filter.iter().all(is_plain) {
            return None;
        }
        let offset = match &plan.offset {
            None => 0,
            Some(_) => usize::try_from(plan.offset_value()?).ok()?,
        };
        let missing = usize::try_from(plan.limit_value()?)
            .ok()?
            .checked_add(offset)?;
        let filtered = plan.filter.is_some().then(|| LogicalPlan {
            ctes: Vec::new(),
            projection: vec![SelectItem::Expr {
                expr: Expr::IntegerLiteral(1),
                alias: None,
            }],
            limit: None,
            offset: None,
            ..plan.clone()
        });
        Some(Self { missing, filtered })
    }

    /// Whether the rows are complete with the `added` ones, which the working
    /// relation in `context` holds.
    pub(super) fn is_reached(
        &mut self,
        added: usize,
        env: &PlanExecutionEnv<'_>,
        context: &mut CteContext,
        outer_row: Option<&BatchRow>,
    ) -> Result<bool, QueryError> {
        let found = match &self.filtered {
            Some(plan) => execute_cte_plan(env, plan, context, outer_row)?.len(),
            None => added,
        };
        self.missing = self.missing.saturating_sub(found);
        Ok(self.missing == 0)
    }
}

fn reads_only(source: &QuerySource, cte: &str) -> bool {
    match source {
        QuerySource::Cte(name) => name == cte,
        QuerySource::Aliased { source, .. } => reads_only(source, cte),
        _ => false,
    }
}

fn keeps_row(item: &SelectItem) -> bool {
    match item {
        SelectItem::Wildcard | SelectItem::Column { .. } => true,
        SelectItem::Expr { expr, .. } => is_plain(expr),
        SelectItem::Function { .. } | SelectItem::WindowFunction { .. } => false,
    }
}

/// Whether `expr` only computes a value from the row: no function, which can be an
/// aggregate, return several rows or have an effect, and no subquery.
fn is_plain(expr: &Expr) -> bool {
    !expr.any_descendant_or_self(&mut |node| {
        matches!(
            node,
            Expr::Function(_) | Expr::Subquery(_) | Expr::Exists(_)
        )
    })
}
