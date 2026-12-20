//! Apply and retain a source projection before its DISTINCT boundary.

use super::source_rows::{apply_projected_distinct, TerminalDistinctKey};
use super::{
    aggregate_exec, ensure_query_memory_budget, filter, plan_uses_aggregate, projection, Batch,
    CassieSession, FunctionMeta, HashMap, LogicalPlan, PhaseExecutionEnv, QueryError, Value,
};
use cassie_runtime::controls::QueryExecutionControls;

pub(super) fn apply_projection_phase(
    batches: Vec<Batch>,
    plan: &LogicalPlan,
    params: &[Value],
    search_context: Option<&filter::SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<projection::OwnedExpanded, QueryError> {
    apply(
        batches,
        (plan, None),
        params,
        search_context,
        user_functions,
        session,
        controls,
    )
}

pub(super) fn apply_with_terminal_key(
    batches: Vec<Batch>,
    plan: &LogicalPlan,
    env: &PhaseExecutionEnv<'_>,
    terminal_key: Option<TerminalDistinctKey>,
) -> Result<projection::OwnedExpanded, QueryError> {
    apply(
        batches,
        (plan, terminal_key),
        env.params,
        env.search_context,
        env.user_functions,
        env.session,
        env.controls,
    )
}

fn apply(
    batches: Vec<Batch>,
    (plan, terminal_key): (&LogicalPlan, Option<TerminalDistinctKey>),
    params: &[Value],
    search_context: Option<&filter::SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<projection::OwnedExpanded, QueryError> {
    let grouped_projection = plan_uses_aggregate(plan)
        .then(|| aggregate_exec::rewrite_aggregate_projection(&plan.projection, &plan.group_by));
    let projection = grouped_projection.as_deref().unwrap_or(&plan.projection);
    let (output_memory, _) = super::super::projection_handoff::ProjectionOutputMemory::admit(
        controls, &batches, projection, false, true,
    )?;
    let batches = projection::project_batches(
        batches,
        projection,
        params,
        search_context,
        user_functions,
        session,
    )?;
    let mut expanded = projection::expand_json_object_keys(batches, projection, controls)?;
    let (_output_memory, owns_projection) =
        output_memory.retain_with_output_lease(controls, expanded.batches_mut())?;
    ensure_query_memory_budget(controls, expanded.batches())?;
    if plan.distinct {
        apply_projected_distinct(
            &mut expanded,
            controls,
            terminal_key.filter(|_| owns_projection),
        )?;
    }
    Ok(expanded)
}
