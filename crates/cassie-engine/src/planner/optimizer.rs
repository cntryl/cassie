//! Engine integration for the generic planner-owned join optimizer.

use crate::catalog::CollectionCardinalityStats;
use crate::planner::logical::LogicalPlan;
use std::collections::HashMap;
use std::hash::BuildHasher;

#[path = "optimizer/cross_joins.rs"]
mod cross_joins;

/// Optimize a bound logical plan without catalog statistics.
#[must_use]
pub fn optimize(plan: LogicalPlan) -> LogicalPlan {
    optimize_with_stats(plan, &HashMap::new())
}

/// Bind eligible crossing equalities, then optimize the generic SQL source tree.
#[must_use]
pub fn optimize_with_stats<S: BuildHasher>(
    mut plan: LogicalPlan,
    cardinality_stats: &HashMap<String, CollectionCardinalityStats, S>,
) -> LogicalPlan {
    cross_joins::bind_equalities(&mut plan);
    plan.source = cassie_planner::optimizer::optimize_inner_joins(plan.source, cardinality_stats);
    plan
}
