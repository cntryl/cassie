//! Blocking phases borrow the captured statement context and actual input rows.
use super::super::subquery_runs::Subqueries;
use super::{
    aggregate_exec, attach_outer_scope, distinct_on_batches, distinct_on_resolving, filter,
    plan_uses_aggregate, settle_batches, sort, window_exec, Batch, BatchRow, CteContext, Expr,
    LogicalPlan, PhaseExecutionEnv, QueryError, SourceExecutionEnv,
};

/// The groups of `batches`, each with the outer row that they were made for.
pub(super) fn aggregate(
    env: &PhaseExecutionEnv<'_>,
    batches: Vec<Batch>,
    plan: &LogicalPlan,
    cte_context: &CteContext,
    outer_row: Option<&BatchRow>,
) -> Result<Vec<Batch>, QueryError> {
    if !plan_uses_aggregate(plan) {
        return Ok(batches);
    }
    let mut batches =
        aggregate_exec::aggregate_query_batches(env.cassie, batches, &env.aggregate_context(plan))?;
    settle_batches(env.controls, &mut batches)?;
    if let Some(outer_row) = outer_row {
        batches = attach_outer_scope(batches, outer_row, env.controls)?;
    }
    super::super::exists_phase::having(
        &SourceExecutionEnv {
            cassie: env.cassie,
            session: env.session,
            binding_context: env.binding_context,
            user_functions: env.user_functions,
            params: env.params,
            parameter_type_oids: env.parameter_type_oids,
            controls: env.controls,
            columns: None,
        },
        cte_context,
        plan,
        batches,
        env.search_context,
    )
}

pub(super) fn window(
    env: &SourceExecutionEnv<'_>,
    ctes: &CteContext,
    batches: Vec<Batch>,
    plan: &LogicalPlan,
    search: Option<&filter::SearchContext>,
) -> Result<Vec<Batch>, QueryError> {
    let grouped_windows = grouped_window_inputs(plan, env.controls)?;
    let projection = grouped_windows
        .as_ref()
        .map_or(plan.projection.as_slice(), |(windows, _)| {
            windows.as_slice()
        });
    let deferred = projection.iter().any(|item| match item {
        crate::sql::ast::SelectItem::WindowFunction { function, .. } => {
            crate::sql::functions::window_inputs(function).any(|expr| {
                super::super::exists_correlated::contains_exists_or_routine_subquery(
                    expr,
                    env.user_functions,
                )
            })
        }
        _ => false,
    });
    let mut batches = if deferred {
        window_exec::apply_resolving(env, ctes, &plan.source, batches, projection, search)?
    } else {
        let direct_source = (grouped_windows.is_none()
            && ctes.is_empty()
            && matches!(&plan.source, crate::sql::ast::QuerySource::Collection(_)))
        .then_some(window_exec::DirectWindowSource {
            catalog: &env.cassie.catalog,
            collection: &plan.collection,
        });
        window_exec::apply_window_functions_with_source(
            (batches, direct_source),
            projection,
            env.params,
            search,
            env.user_functions,
            env.session,
            env.controls,
        )?
    };
    settle_batches(env.controls, &mut batches)?;
    Ok(batches)
}

pub(super) fn sort(
    env: &SourceExecutionEnv<'_>,
    ctes: &CteContext,
    mut batches: Vec<Batch>,
    plan: &LogicalPlan,
    search: Option<&filter::SearchContext>,
) -> Result<Vec<Batch>, QueryError> {
    let grouped_order = plan_uses_aggregate(plan).then(|| {
        aggregate_exec::rewrite_aggregate_order(&plan.order, &plan.projection, &plan.group_by)
    });
    let (order, projection) = match &grouped_order {
        Some(order) => (order.as_slice(), &[][..]),
        None => (plan.order.as_slice(), plan.projection.as_slice()),
    };
    let eval = sort::EvalInput {
        order,
        projection,
        params: env.params,
        search_context: search,
        user_functions: env.user_functions,
        session: env.session,
    };
    if !plan.distinct_on.is_empty() || (plan.set.is_none() && !plan.order.is_empty()) {
        let input = env.controls.explain_input_rows(&batches);
        batches = env.controls.with_explain_phase(
            cassie_runtime::request::ExplainPhase::Sort,
            input,
            || {
                let sorted = if sort::requires_resolver(&eval) {
                    let order = eval.resolved_order();
                    let eval = sort::EvalInput {
                        order: &order,
                        projection: &[],
                        ..eval
                    };
                    let subqueries =
                        Subqueries::of(&plan.source, order.iter().map(|order| &order.expr));
                    let evaluate = |row: &BatchRow, expr: &Expr| {
                        super::super::exists_phase::evaluate(
                            env,
                            ctes,
                            &subqueries,
                            row,
                            expr,
                            search,
                        )
                    };
                    sort::sort_batches_resolving(batches, &eval, env.controls, &evaluate)?
                } else {
                    sort::sort_batches_with_controls(batches, &eval, env.controls)?
                };
                Ok::<_, QueryError>(sorted)
            },
        )?;
    }
    if !plan.distinct_on.is_empty() {
        let grouped_keys = if plan_uses_aggregate(plan)
            && plan
                .distinct_on
                .iter()
                .any(crate::sql::functions::contains_aggregate)
        {
            let mut memory = env.controls.reserve_query_memory(0)?;
            let mut keys = Vec::new();
            for expr in &plan.distinct_on {
                memory.try_grow(crate::sql::parse_analysis::expression_clone_bytes(
                    expr,
                    0,
                    env.controls,
                )?)?;
                cassie_runtime::memory::owned::grow_vec(&mut keys, 1, &mut memory)?;
                keys.push(aggregate_exec::rewrite_aggregate_expr(expr, &plan.group_by));
            }
            Some((keys, memory))
        } else {
            None
        };
        let keys = grouped_keys
            .as_ref()
            .map_or(plan.distinct_on.as_slice(), |(keys, _)| keys.as_slice());
        let has_subquery = keys.iter().any(|key| {
            super::super::exists_correlated::contains_exists_or_routine_subquery(
                key,
                env.user_functions,
            )
        });
        batches = if has_subquery {
            let subqueries = Subqueries::of(&plan.source, keys);
            let evaluate = |row: &BatchRow, expr: &Expr| {
                super::super::exists_phase::evaluate(env, ctes, &subqueries, row, expr, search)
            };
            distinct_on_resolving(batches, keys, env.user_functions, env.controls, &evaluate)?
        } else {
            distinct_on_batches(
                batches,
                keys,
                env.params,
                search,
                env.user_functions,
                env.session,
                env.controls,
            )?
        };
        settle_batches(env.controls, &mut batches)?;
    }
    Ok(batches)
}

impl PhaseExecutionEnv<'_> {
    pub(super) fn aggregate_context<'a>(
        &'a self,
        plan: &'a LogicalPlan,
    ) -> aggregate_exec::AggregateExecutionContext<'a> {
        aggregate_exec::AggregateExecutionContext {
            plan,
            params: self.params,
            parameter_type_oids: self.parameter_type_oids,
            search_context: self.search_context,
            user_functions: self.user_functions,
            session: self.session,
            controls: self.controls,
            #[cfg(test)]
            after_partition_row: None,
        }
    }
}

pub(super) fn prepare_subtotal(
    env: &SourceExecutionEnv<'_>,
    phase: &PhaseExecutionEnv<'_>,
    ctes: &CteContext,
    plan: &LogicalPlan,
    batches: &mut [Batch],
) -> Result<Option<aggregate_exec::subtotal::PreparedPlan>, QueryError> {
    let subqueries = Subqueries::of(
        &plan.source,
        plan.group_by
            .iter()
            .chain(&plan.having)
            .chain(plan.order.iter().map(|order| &order.expr)),
    )
    .and_items(&plan.projection);
    plan.grouping_subtotal
        .then(|| {
            aggregate_exec::subtotal::prepare_plan(
                batches,
                &phase.aggregate_context(plan),
                &|row, expr, memory| {
                    super::super::exists_phase::evaluate_with_owner(
                        env,
                        ctes,
                        &subqueries,
                        row,
                        expr,
                        phase.search_context,
                        memory,
                    )
                },
            )
        })
        .transpose()
}

type GroupedWindows = (
    Vec<crate::sql::ast::SelectItem>,
    cassie_runtime::controls::QueryMemoryReservation,
);

fn grouped_window_inputs(
    plan: &LogicalPlan,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<Option<GroupedWindows>, QueryError> {
    use crate::sql::ast::SelectItem;
    if !plan_uses_aggregate(plan)
        || !plan
            .projection
            .iter()
            .any(|item| matches!(item, SelectItem::WindowFunction { .. }))
    {
        return Ok(None);
    }
    let mut memory = controls.reserve_query_memory(0)?;
    let mut windows = Vec::new();
    for item in &plan.projection {
        if !matches!(item, SelectItem::WindowFunction { .. }) {
            continue;
        }
        memory.try_grow(cassie_runtime::memory::retained::mul(
            crate::sql::parse_analysis::item_clone_bytes(item, 0, controls)?,
            2,
        )?)?;
        cassie_runtime::memory::owned::grow_vec(&mut windows, 1, &mut memory)?;
        let mut window = item.clone();
        if let SelectItem::WindowFunction { function, .. } = &mut window {
            for expr in function
                .args
                .iter_mut()
                .chain(function.filter.as_deref_mut())
                .chain(&mut function.partition_by)
                .chain(function.order_by.iter_mut().map(|key| &mut key.expr))
            {
                *expr = aggregate_exec::rewrite_aggregate_expr(expr, &plan.group_by);
            }
        }
        windows.push(window);
    }
    Ok(Some((windows, memory)))
}
