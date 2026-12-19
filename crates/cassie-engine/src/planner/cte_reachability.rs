//! Connect bound plans and query resource limits to the syntax-level dependency walk.
use crate::planner::logical::LogicalPlan;
use cassie_planner::SelectParts;

pub(crate) fn plan_parts(plan: &LogicalPlan) -> SelectParts<'_, crate::sql::SubqueryOutcome> {
    SelectParts {
        ctes: &plan.ctes,
        source: &plan.source,
        projection: &plan.projection,
        filter: plan.filter.as_ref(),
        group_by: &plan.group_by,
        having: plan.having.as_ref(),
        order: &plan.order,
        distinct_on: &plan.distinct_on,
        limit: plan.limit.as_ref(),
        offset: plan.offset.as_ref(),
        set: plan.set.as_deref(),
    }
}
