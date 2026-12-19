use crate::sql::{binder::BoundStatement, SubqueryOutcome};
use cassie_runtime::CassieError;

mod clone_size;
pub(crate) use clone_size::plan_clone_bytes;

#[path = "logical/reserved_id.rs"]
mod reserved_id;
pub use reserved_id::{
    collection_declares_id, rewrite_expr_for_schema, rewrite_reserved_id_references,
};

/// Engine AST attachment specialized for runtime subquery outcomes.
pub type LogicalPlan = cassie_planner::logical::LogicalPlan<SubqueryOutcome>;

/// Engine AST attachment specialized for runtime subquery outcomes.
pub type LogicalCommand = cassie_planner::logical::LogicalCommand<SubqueryOutcome>;

/// Build a logical plan for an already-bound statement and adapt planner diagnostics.
///
/// # Errors
/// Returns the existing Cassie planner or unsupported-command diagnostic.
pub fn plan(bound: &BoundStatement) -> Result<LogicalPlan, CassieError> {
    let mut plan =
        cassie_planner::logical::plan(&bound.statement.statement).map_err(|error| match error {
            cassie_planner::logical::LogicalPlanError::Planner(message) => {
                CassieError::Planner(message)
            }
            cassie_planner::logical::LogicalPlanError::Unsupported(message) => {
                CassieError::Unsupported(message)
            }
        })?;
    super::lateral_filter::push_into_lateral_join(&mut plan);
    Ok(plan)
}

#[cfg(test)]
#[path = "logical/error_tests.rs"]
mod error_tests;
