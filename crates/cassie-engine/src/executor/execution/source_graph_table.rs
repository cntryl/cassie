//! Entry point for a bound `GRAPH_TABLE` source (#1257); the work lives in `graph_table/`.

#[path = "graph_table/mod.rs"]
mod graph_table;

use super::{finalize_source_batches, BatchRow, QuerySource, SourceExecution, SourceExecutionEnv};
pub(crate) use graph_table::explain_sources as explain_graph_sources;
pub(super) use graph_table::{bare_count_output_name, count_row};

pub(super) fn execute(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    outer_row: Option<&BatchRow>,
    qualify: bool,
) -> SourceExecution {
    graph_table::execute(env, source, outer_row, qualify)
}

pub(super) fn try_execute_count(
    env: &SourceExecutionEnv<'_>,
    plan: &crate::planner::logical::LogicalPlan,
    outer_row: Option<&BatchRow>,
) -> Result<Option<Vec<BatchRow>>, super::QueryError> {
    graph_table::try_execute_count(env, plan, outer_row)
}

pub(super) fn execute_weighted(
    env: &SourceExecutionEnv<'_>,
    name: &str,
    function: &crate::sql::ast::FunctionCall,
    outer_row: Option<&BatchRow>,
    qualify: bool,
    ctes: &super::CteContext,
) -> SourceExecution {
    graph_table::execute_weighted(env, name, function, outer_row, qualify, ctes)
}
