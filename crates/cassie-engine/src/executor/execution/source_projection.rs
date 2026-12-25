//! Apply and retain a source projection before its DISTINCT boundary.

use super::source_rows::{apply_projected_distinct, TerminalDistinctKey};
use super::{
    aggregate_exec, filter, plan_uses_aggregate, projection, Batch, CassieSession, FunctionMeta,
    HashMap, LogicalPlan, PhaseExecutionEnv, QueryError, Value,
};
use crate::sql::ast::{Expr, FunctionCall, SelectItem};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};
use std::sync::Arc;

fn nextval(item: &SelectItem) -> Option<&FunctionCall> {
    let function = match item {
        SelectItem::Function { function, .. } => function,
        SelectItem::Expr {
            expr: Expr::Function(function),
            ..
        } => function.as_ref(),
        _ => return None,
    };
    matches!(function.name.as_str(), "nextval" | "pg_catalog.nextval").then_some(function)
}

fn ordered_sequence_index(order: &Expr, projection: &[SelectItem]) -> Option<usize> {
    if let Some(target) = super::sort::alias_item(order, projection) {
        nextval(target)?;
        return projection
            .iter()
            .position(|item| std::ptr::eq(item, target));
    }
    let Expr::Function(function) = order else {
        return None;
    };
    projection
        .iter()
        .position(|item| nextval(item).is_some_and(|call| function.structurally_eq(call)))
}

/// A projected nextval used as an ordering key must run for every input row.
/// The output reads that same value rather than advancing the sequence again.
pub(super) fn ordered_sequences(
    env: &super::SourceExecutionEnv<'_>,
    ctes: &super::CteContext,
    batches: &mut [Batch],
    plan: &LogicalPlan,
) -> Result<Option<(LogicalPlan, QueryMemoryReservation)>, QueryError> {
    if plan.order.is_empty()
        || plan.set.is_some()
        || plan_uses_aggregate(plan)
        || !plan.projection.iter().any(|item| nextval(item).is_some())
        || !plan
            .order
            .iter()
            .any(|order| ordered_sequence_index(&order.expr, &plan.projection).is_some())
    {
        return Ok(None);
    }
    let controls = env.controls;
    let mut memory = controls
        .reserve_query_memory(crate::planner::logical::plan_clone_bytes(plan, controls)?)?;
    let mut rewritten = plan.clone();
    for (index, item) in plan.projection.iter().enumerate() {
        let Some(call) = nextval(item) else {
            continue;
        };
        let mut key = None;
        for (original, order) in plan.order.iter().zip(&mut rewritten.order) {
            if ordered_sequence_index(&original.expr, &plan.projection) == Some(index) {
                let name = key.get_or_insert_with(|| format!("\0cassie_ordered_sequence_{index}"));
                memory.try_grow(name.len())?;
                order.expr = Expr::Column(name.clone());
            }
        }
        let Some(key) = key else {
            continue;
        };
        let expr = Expr::Function(Box::new(call.clone()));
        let subqueries = super::super::subquery_runs::Subqueries::of(&plan.source, [&expr]);
        for row in batches.iter_mut().flatten() {
            controls.check_interruption()?;
            let bytes = add(
                row.plain_entries_bytes()?,
                key.len() + std::mem::size_of::<(String, Value)>(),
            )?;
            let owner = controls.reserve_query_memory(mul(bytes, 2)?)?;
            let value =
                super::super::exists_phase::evaluate(env, ctes, &subqueries, row, &expr, None)?;
            row.attach_operator_memory(controls, Arc::new(owner))?;
            row.append_value(key.as_str(), value);
        }
        rewritten.projection[index] = SelectItem::Column {
            name: key,
            alias: Some(item.output_name()),
        };
    }
    Ok(Some((rewritten, memory)))
}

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
    mut batches: Vec<Batch>,
    plan: &LogicalPlan,
    env: &PhaseExecutionEnv<'_>,
    terminal_key: Option<TerminalDistinctKey>,
) -> Result<projection::OwnedExpanded, QueryError> {
    keep_page(&mut batches, plan);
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

/// A scalar projection runs only for the prefix that LIMIT consumes, after
/// sorting. OFFSET still consumes its rows. DISTINCT, set operations and
/// expanding projections need their complete input before pagination.
pub(super) fn keep_page(batches: &mut [Batch], plan: &LogicalPlan) {
    if plan.distinct
        || !plan.distinct_on.is_empty()
        || plan.set.is_some()
        || projection::expands_json_object_keys(&plan.projection)
    {
        return;
    }
    let bound = |value: Option<i64>| value.and_then(|value| usize::try_from(value).ok());
    let Some(limit) = bound(plan.limit_value()) else {
        return;
    };
    if plan.offset.is_some() && plan.offset_value().is_none() {
        return;
    }
    let mut left = if limit == 0 {
        0
    } else {
        limit.saturating_add(bound(plan.offset_value()).unwrap_or(0))
    };
    for batch in batches {
        batch.truncate(left);
        left -= batch.len();
    }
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
