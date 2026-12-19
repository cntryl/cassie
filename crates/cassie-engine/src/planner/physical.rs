//! Engine specialization of the planner-owned physical plan model.

use crate::sql::SubqueryOutcome;

/// Physical plan with engine runtime subquery outcomes and the catalog collection schema.
pub type PhysicalPlan =
    cassie_planner::physical::PhysicalPlan<SubqueryOutcome, cassie_catalog::CollectionSchema>;
