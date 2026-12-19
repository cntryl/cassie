//! Connect bound plans and query resource limits to the syntax-level dependency walk.
use crate::app::CassieError;
use crate::planner::logical::LogicalPlan;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use cassie_planner::{Controls, SelectParts};

impl Controls for QueryExecutionControls {
    type Error = CassieError;
    type Reservation = QueryMemoryReservation;

    fn check_interruption(&self) -> Result<(), Self::Error> {
        Self::check_interruption(self)
    }
    fn reserve_query_memory(&self, bytes: usize) -> Result<Self::Reservation, Self::Error> {
        Self::reserve_query_memory(self, bytes)
    }
    fn depth_error() -> Self::Error {
        CassieError::ResourceLimit("CTE dependency nesting exceeds 128 levels".into())
    }
}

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
