//! Engine integration for the generic planner-owned join optimizer.

use crate::catalog::{Catalog, CollectionCardinalityStats};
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
    cross_joins::bind_equalities(&mut plan, &|_, _| false);
    plan.source = cassie_planner::optimizer::optimize_inner_joins(plan.source, cardinality_stats);
    plan
}

/// Turn the comma-separated relations of `plan` that its `WHERE` compares into
/// inner joins. The catalog tells to which relation a bare column name belongs.
pub(crate) fn connect_relations(plan: &mut LogicalPlan, catalog: &Catalog) {
    cross_joins::bind_equalities(plan, &|relation, column| {
        catalog.field_type(relation, column).is_some()
    });
}

/// `plan` after [`connect_relations`], when it has relations to connect.
pub(crate) fn connected(plan: &LogicalPlan, catalog: &Catalog) -> Option<LogicalPlan> {
    (plan.filter.is_some() && cross_joins::has_cross_join(&plan.source)).then(|| {
        let mut connected = plan.clone();
        connect_relations(&mut connected, catalog);
        connected
    })
}
