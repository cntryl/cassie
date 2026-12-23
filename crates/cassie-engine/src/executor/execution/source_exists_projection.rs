//! Admit correlated output in its existing projection and DISTINCT phase.
use super::{
    aggregate_exec, distinct_batches, ensure_query_memory_budget, plan_uses_aggregate, Batch,
    CteContext, LogicalPlan, QueryError, SourceExecutionEnv,
};

pub(super) fn apply(
    env: &SourceExecutionEnv<'_>,
    mut batches: Vec<Batch>,
    plan: &LogicalPlan,
    context: &CteContext,
    search: Option<&super::filter::SearchContext>,
) -> Result<Vec<Batch>, QueryError> {
    // The subqueries of rows after the page cannot change the result.
    if !plan.distinct && plan.distinct_on.is_empty() && plan.set.is_none() {
        keep_page(&mut batches, plan);
    }
    let grouped = plan_uses_aggregate(plan)
        .then(|| aggregate_exec::rewrite_aggregate_projection(&plan.projection, &plan.group_by));
    let projection = grouped.as_deref().unwrap_or(&plan.projection);
    let (memory, _) = super::super::projection_handoff::ProjectionOutputMemory::admit(
        env.controls,
        &batches,
        projection,
        false,
        true,
    )?;
    let mut batches = super::super::exists_projection::project(
        env,
        context,
        &plan.source,
        batches,
        projection,
        search,
    )?;
    let _memory = memory.retain(env.controls, &mut batches)?;
    ensure_query_memory_budget(env.controls, &batches)?;
    if plan.distinct {
        batches = distinct_batches(batches, env.controls)?;
        ensure_query_memory_budget(env.controls, &batches)?;
    }
    Ok(batches)
}

fn keep_page(batches: &mut [Batch], plan: &LogicalPlan) {
    let bound = |value: Option<i64>| value.and_then(|value| usize::try_from(value).ok());
    let Some(limit) = bound(plan.limit_value()) else {
        return;
    };
    let mut left = limit.saturating_add(bound(plan.offset_value()).unwrap_or(0));
    if plan.offset.is_some() && plan.offset_value().is_none() {
        return;
    }
    for batch in batches {
        batch.truncate(left);
        left -= batch.len();
    }
}
