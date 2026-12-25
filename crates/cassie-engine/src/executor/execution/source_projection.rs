//! Apply and retain a source projection before its DISTINCT boundary.

use super::source_rows::{apply_projected_distinct, TerminalDistinctKey};
use super::{
    aggregate_exec, filter, plan_uses_aggregate, projection, Batch, CassieSession, FunctionMeta,
    HashMap, LogicalPlan, PhaseExecutionEnv, QueryError, Value,
};
use crate::sql::ast::{Expr, SelectItem};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};
use std::sync::Arc;

fn ordered_projection_index(order: &Expr, projection: &[SelectItem]) -> Option<usize> {
    if let Some(target) = super::sort::alias_item(order, projection) {
        return projection
            .iter()
            .position(|item| std::ptr::eq(item, target));
    }
    projection.iter().position(|item| match (order, item) {
        (Expr::Function(call), SelectItem::Function { function, .. }) => {
            call.structurally_eq(function)
        }
        (_, SelectItem::Expr { expr, .. }) => order.structurally_eq(expr),
        _ => false,
    })
}

/// A volatile output used as an ordering key must run for every input row.
/// The projection then reads the value that the sort used.
pub(super) fn ordered_volatile_outputs(
    env: &super::SourceExecutionEnv<'_>,
    ctes: &super::CteContext,
    batches: &mut [Batch],
    plan: &LogicalPlan,
    search: Option<&filter::SearchContext>,
) -> Result<Option<(LogicalPlan, QueryMemoryReservation)>, QueryError> {
    let volatile = |item: &SelectItem| {
        matches!(item, SelectItem::Expr { .. } | SelectItem::Function { .. })
            && super::super::volatile_plan_inspection::item_evaluates_volatile(
                item,
                &env.cassie.catalog,
            )
    };
    if plan.order.is_empty()
        || plan.set.is_some()
        || plan_uses_aggregate(plan)
        || !plan
            .order
            .iter()
            .filter_map(|order| ordered_projection_index(&order.expr, &plan.projection))
            .any(|index| volatile(&plan.projection[index]))
    {
        return Ok(None);
    }
    let controls = env.controls;
    let mut memory = controls
        .reserve_query_memory(crate::planner::logical::plan_clone_bytes(plan, controls)?)?;
    let mut rewritten = plan.clone();
    for (index, item) in plan.projection.iter().enumerate() {
        if !volatile(item) {
            continue;
        }
        let mut key = None;
        for (original, order) in plan.order.iter().zip(&mut rewritten.order) {
            if ordered_projection_index(&original.expr, &plan.projection) == Some(index) {
                let name = key.get_or_insert_with(|| format!("\0cassie_ordered_sequence_{index}"));
                memory.try_grow(name.len())?;
                order.expr = Expr::Column(name.clone());
            }
        }
        let Some(key) = key else {
            continue;
        };
        let expr = match item {
            SelectItem::Function { function, .. } => Expr::Function(Box::new(function.clone())),
            SelectItem::Expr { expr, .. } => expr.clone(),
            _ => unreachable!("only volatile expression and function outputs are selected"),
        };
        let subqueries = super::super::subquery_runs::Subqueries::of(&plan.source, [&expr]);
        for row in batches.iter_mut().flatten() {
            controls.check_interruption()?;
            let bytes = add(
                row.plain_entries_bytes()?,
                key.len() + std::mem::size_of::<(String, Value)>(),
            )?;
            let owner = filter::EvaluationMemory::new(controls)?;
            owner.grow(mul(bytes, 2)?)?;
            let value = super::super::exists_phase::evaluate_with_owner(
                env,
                ctes,
                &subqueries,
                row,
                &expr,
                search,
                &owner,
            )?;
            row.attach_operator_memory(controls, Arc::new(owner.into_reservation()))?;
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
