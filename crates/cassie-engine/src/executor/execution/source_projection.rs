//! Apply and retain a source projection before its DISTINCT boundary.

use super::source_rows::{apply_projected_distinct, TerminalDistinctKey};
use super::{
    aggregate_exec, filter, plan_uses_aggregate, projection, Batch, CassieSession, FunctionMeta,
    HashMap, LogicalPlan, PhaseExecutionEnv, QueryError, Value,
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
    let mut output_memory = super::super::projection_handoff::ProjectionOutputMemory::admit(
        controls, session, &batches, projection,
    )?;
    let batches = output_memory.project(controls, batches, |batches, charge| {
        projection::project_batches_charging(
            batches,
            projection,
            &crate::executor::filter::evaluation::ProjectionValueContext {
                params,
                search: search_context,
                functions: user_functions,
                session,
                resolver: None,
            },
            charge,
        )
    })?;
    let mut expanded = projection::expand_json_object_keys(batches, projection, controls)?;
    output_memory.settle(controls, expanded.batches_mut())?;
    if plan.distinct {
        apply_projected_distinct(&mut expanded, controls, terminal_key)?;
    }
    Ok(expanded)
}
