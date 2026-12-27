//! A grouped star join enters the source pipeline at the aggregate phase's
//! output: its group rows come from typed batches, and every later phase
//! (HAVING, windows, ORDER BY, projection, LIMIT) runs exactly as it does for
//! group rows built from joined source rows.

use super::{
    aggregate_exec, apply_projection_phase, finalize_plan_rows, phases, plan_inspection,
    plan_uses_aggregate, record_plan_metrics, settle_batches, CteContext, HashSet, Instant,
    LogicalPlan, QueryError, SourceExecutionEnv,
};

pub(super) fn try_execute(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
) -> Result<Option<super::super::owned_rows::OwnedRows>, QueryError> {
    let grouped = !plan.group_by.is_empty() && plan_uses_aggregate(plan);
    let distinct = plan.group_by.is_empty() && plan.distinct && plan.filter.is_none();
    if !(grouped || distinct)
        || !matches!(plan.source, super::QuerySource::Join { .. })
        || super::super::exists_projection::contains_routine_subquery(
            &plan.projection,
            env.user_functions,
        )
    {
        return Ok(None);
    }
    // A selective index anchor lets the typed path read only the qualifying
    // fact rows. Without one, an anchor the chain would seek keeps the join
    // with the chain, which reads only those rows where this path scans.
    let selected = super::source_join::selective_first_relation_rows(env, plan)?;
    if selected.is_none() && super::source_join::indexed_join_chain_anchors(env, plan)? {
        return Ok(None);
    }
    let fulltext = plan_inspection::SearchFields::for_plan(plan, env.params);
    if !fulltext.scored.is_empty() || !fulltext.snippets.is_empty() || !fulltext.expanded.is_empty()
    {
        return Ok(None);
    }
    let started_at = Instant::now();
    let phase_env = env.phase_env(None);
    // Group rows carry no per-row snapshot slots, so the subtotal plan needs no rows.
    let subtotal = phases::prepare_subtotal(env, &phase_env, cte_context, plan, &mut [])?;
    let plan = subtotal.as_ref().map_or(plan, |prepared| &prepared.plan);
    // Subquery inputs are materialized onto source rows, which this path never builds.
    if super::super::subquery_columns::materialize(env, cte_context, plan, &mut [], None)?.is_some()
    {
        return Ok(None);
    }
    let Some(mut batches) =
        aggregate_exec::typed::try_execute_star_groups(env, plan, selected.as_ref())?
    else {
        return Ok(None);
    };
    settle_batches(env.controls, &mut batches)?;
    let batches = super::super::exists_phase::having(env, cte_context, plan, batches, None)?;
    let batches = phases::window(env, cte_context, batches, plan, None)?;
    let batches = phases::sort(env, cte_context, batches, plan, None)?;
    let batches = apply_projection_phase(
        batches,
        plan,
        env.params,
        None,
        env.user_functions,
        env.session,
        env.controls,
    )?;
    let rows = finalize_plan_rows(&phase_env, plan, cte_context, batches, None)?;
    record_plan_metrics(
        env.cassie,
        env.controls,
        plan,
        &HashSet::new(),
        started_at.elapsed(),
        0,
        rows.len(),
    );
    Ok(Some(rows))
}
