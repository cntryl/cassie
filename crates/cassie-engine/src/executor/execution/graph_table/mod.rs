//! Exact execution of a bound `GRAPH_TABLE` source (#1257).
//!
//! Every table the pattern reads is scanned through the statement's ordinary read path, so
//! the statement sees exactly what a scan of those tables sees. Adjacency is built per
//! statement over the visible rows, paths are enumerated under the pattern's mode, except
//! those that a shortest selector is known to drop, the selector ranks them by the
//! documented total order, and the pattern `WHERE` and `COLUMNS` run on the selected paths.
//! The complete result is materialized before any row leaves the source.

mod access;
mod bindings;
mod cache;
mod eval;
mod keys;
mod lazy;
mod lazy_rows;
mod multi;
mod path_value;
mod plan;
mod project;
mod select;
mod store;
mod walk;
mod weighted;
mod weighted_args;
mod weighted_run;
mod weighted_search;
mod weighted_validate;
mod weighted_validation_index;
mod weighted_weight;

pub(super) use weighted::execute as execute_weighted;

use std::sync::Arc;

use super::super::{batch, source_collection, BatchRow, QueryError, SourceExecutionEnv};
use super::{finalize_source_batches, SourceExecution};
use crate::sql::ast::{Expr, QuerySource, SelectItem, TableFunctionForm};
use crate::types::DataType;

fn failure(message: &str) -> QueryError {
    QueryError::Cassie(cassie_runtime::CassieError::Execution(message.to_owned()))
}

/// Runs the `GRAPH_TABLE` source `source`; `outer_row` supplies the correlated columns of a
/// `LATERAL` source.
pub(super) fn execute(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    outer_row: Option<&BatchRow>,
    qualify: bool,
) -> SourceExecution {
    let QuerySource::TableFunction {
        name,
        form: Some(form),
        lateral,
        ..
    } = source
    else {
        return Err(failure("GRAPH_TABLE source has no pattern"));
    };
    let TableFunctionForm::GraphTable(table) = form.as_ref() else {
        return Err(failure("GRAPH_TABLE source has no pattern"));
    };
    env.controls.check_interruption()?;
    let binding = table
        .binding
        .as_ref()
        .ok_or_else(|| failure("GRAPH_TABLE source was not bound"))?;
    let graph = env
        .cassie
        .catalog
        .get_property_graph(&binding.graph)
        .ok_or_else(|| failure("the property graph of a GRAPH_TABLE no longer exists"))?;
    let plans = plan::Plan::build_all(table, &graph)?;
    let eval = eval::Evaluator::new(env, if *lateral { outer_row } else { None })?;
    let mut output = env.controls.reserve_query_memory(0)?;
    let rows = {
        let mut traversal = env.controls.reserve_query_memory(0)?;
        let access = access::Access::choose_all(env.cassie, env.session, &plans);
        let mut store = if access.forced_exact {
            store::Store::load(env, &plans, &mut traversal)?
        } else {
            store::Store::lazy(env, &plans[0].graph, access)?
        };
        let (selected, branches) = multi::run(env, &plans, &mut store, &eval, &mut traversal)?;
        let rows = project::rows(env, &plans, &store, &eval, &selected, &mut output)?;
        store.record_reads(env, 0);
        if branches.len() > 1 {
            env.cassie.runtime.record_graph_branches(
                branches.iter().map(|branch| branch.expansions).collect(),
                branches.iter().map(|branch| branch.paths).collect(),
            );
        }
        rows
    };
    env.controls.check_interruption()?;
    #[cfg(test)]
    crate::executor::execution::graph_memory_test_observer::record(
        "before_graph_output_metadata",
        output.bytes(),
    );
    output.try_grow(project::metadata_bytes(&binding.output, rows.len())?)?;
    #[cfg(test)]
    crate::executor::execution::graph_memory_test_observer::record(
        "copy_graph_output_metadata",
        output.bytes(),
    );
    let types = Arc::new(binding.output.clone());
    let lease = Arc::new(output);
    let rows = rows
        .into_iter()
        .map(|mut row| {
            row.set_data_types(Arc::clone(&types));
            row.with_query_memory(Some(Arc::clone(&lease)))
        })
        .collect::<Vec<_>>();
    let text_fields = binding
        .output
        .iter()
        .enumerate()
        .filter(|(_, data_type)| **data_type == DataType::Text)
        .map(|(index, _)| crate::sql::table_sources::physical_name(index))
        .collect();
    let batches = batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE);
    finalize_source_batches(env, batches, text_fields, qualify, name)
}

/// Executes a single `COUNT(*)` over default `ALL PATHS` without retaining completed
/// candidates. Ranked selectors and multi-pattern joins retain the established path.
pub(super) fn try_execute_count(
    env: &SourceExecutionEnv<'_>,
    plan: &crate::planner::logical::LogicalPlan,
    outer_row: Option<&BatchRow>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some(output_name) = bare_count_output_name(plan) else {
        return Ok(None);
    };
    let source = match &plan.source {
        QuerySource::Aliased { source, .. } => source.as_ref(),
        source => source,
    };
    let QuerySource::TableFunction {
        name: _,
        form: Some(form),
        lateral,
        ..
    } = source
    else {
        return Ok(None);
    };
    let TableFunctionForm::GraphTable(table) = form.as_ref() else {
        return Ok(None);
    };
    if table.effective_selector() != crate::sql::ast::GraphSelector::default()
        || table
            .columns
            .iter()
            .any(|column| !matches!(column.expr, Expr::Column(_)))
    {
        return Ok(None);
    }
    let binding = table
        .binding
        .as_ref()
        .ok_or_else(|| failure("GRAPH_TABLE source was not bound"))?;
    let graph = env
        .cassie
        .catalog
        .get_property_graph(&binding.graph)
        .ok_or_else(|| failure("the property graph of a GRAPH_TABLE no longer exists"))?;
    let plans = plan::Plan::build_all(table, &graph)?;
    if plans.len() != 1 {
        return Ok(None);
    }
    let eval = eval::Evaluator::new(env, if *lateral { outer_row } else { None })?;
    let (count, expansions) = {
        let mut traversal = env.controls.reserve_query_memory(0)?;
        let access = access::Access::choose_all(env.cassie, env.session, &plans);
        let mut store = if access.forced_exact {
            store::Store::load(env, &plans, &mut traversal)?
        } else {
            store::Store::lazy(env, &plans[0].graph, access)?
        };
        let walk = walk::Walk::new(env, &plans[0], &mut store, &eval, &mut traversal);
        let (count, expansions) = walk.run_count()?;
        store.record_reads(env, 0);
        (count, expansions)
    };
    env.cassie
        .runtime
        .record_graph_branches(vec![expansions], vec![count]);
    let value = i64::try_from(count)
        .map_err(|_| QueryError::General("graph path count overflow".to_owned()))?;
    count_row(env, output_name, value).map(|row| Some(vec![row]))
}

/// The only row of a plan that counts its source.
pub(in crate::executor::execution) fn count_row(
    env: &SourceExecutionEnv<'_>,
    output_name: String,
    value: i64,
) -> Result<BatchRow, QueryError> {
    let bytes = cassie_runtime::memory::retained::add(
        std::mem::size_of::<BatchRow>() + 2 * std::mem::size_of::<usize>(),
        output_name.len(),
    )?;
    let memory = Arc::new(env.controls.reserve_query_memory(bytes)?);
    let row = BatchRow::from_projected_values(vec![(
        output_name.into(),
        crate::types::Value::Int64(value),
    )])
    .with_query_memory(Some(memory));
    Ok(row)
}

/// The column of a plan that only counts the rows of its source.
pub(in crate::executor::execution) fn bare_count_output_name(
    plan: &crate::planner::logical::LogicalPlan,
) -> Option<String> {
    if plan.command.is_some()
        || !plan.ctes.is_empty()
        || plan.filter.is_some()
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || !plan.order.is_empty()
        || plan.limit.is_some()
        || plan.offset.is_some()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || plan.set.is_some()
    {
        return None;
    }
    let [item @ SelectItem::Function { function, .. }] = plan.projection.as_slice() else {
        return None;
    };
    if !function.name.eq_ignore_ascii_case("count")
        || function.is_distinct()
        || function.filter.is_some()
        || !function.order_by.is_empty()
        || !matches!(function.args.as_slice(), [Expr::Column(name)] if name == "*")
    {
        return None;
    }
    Some(item.output_name())
}

/// The `EXPLAIN` description of every `GRAPH_TABLE` source reachable from `source`: its
/// graph and the access path of each mapping.
pub(crate) fn explain_sources(
    cassie: &crate::app::Cassie,
    session: Option<&crate::app::CassieSession>,
    source: &QuerySource,
    out: &mut Vec<String>,
) {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            explain_sources(cassie, session, source, out);
        }
        QuerySource::Join { left, right, .. } => {
            explain_sources(cassie, session, left, out);
            explain_sources(cassie, session, right, out);
        }
        QuerySource::Subquery { select, .. } => {
            explain_sources(cassie, session, &select.source, out);
        }
        QuerySource::TableFunction {
            form: Some(form), ..
        } => {
            let TableFunctionForm::GraphTable(table) = form.as_ref() else {
                return;
            };
            let Some(graph) = table
                .binding
                .as_ref()
                .and_then(|binding| cassie.catalog.get_property_graph(&binding.graph))
            else {
                return;
            };
            let name = graph.name.clone();
            let Ok(plans) = plan::Plan::build_all(table, &graph) else {
                return;
            };
            let access = access::Access::choose_all(cassie, session, &plans);
            let described = plans
                .iter()
                .enumerate()
                .map(|(branch, plan)| {
                    let text = access::describe(&access, plan, &plan.graph);
                    if plans.len() > 1 {
                        format!("pattern[{branch}]{{{text}}}")
                    } else {
                        text
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let join = if plans.len() > 1 {
                format!("patterns={} join=shared_vertex ", plans.len())
            } else {
                String::new()
            };
            out.push(format!("graph_table={name} {join}{described}"));
        }
        _ => {}
    }
}
