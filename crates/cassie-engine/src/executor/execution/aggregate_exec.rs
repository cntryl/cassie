use crate::types::semantic_index::{Entry, KeyedMap};
use std::collections::HashMap;
use std::thread;

use crate::app::{Cassie, CassieSession};
use crate::catalog::FunctionMeta;
use crate::executor::batch::{self, Batch, BatchRow};
use crate::executor::filter;
use crate::executor::semantic::SemanticKey;
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, FunctionCall, SelectItem};
use crate::types::{ColumnName, Value};
use cassie_runtime::controls::QueryExecutionControls;

use super::{aggregate_signature, check_timeout, group_expr_name, QueryError};

#[path = "aggregate_exec/bitwise.rs"]
mod bitwise;
mod boolean;
mod bounded_rollup;
pub(super) use bounded_rollup::IntegerRollupGroups;
mod collection_json;
mod group_keys;
#[path = "aggregate_exec/group_memory.rs"]
mod group_memory;
mod group_rows;
mod group_size;

pub(super) fn window_row_entry_bytes(
    values: &[(ColumnName, Value)],
    controls: &QueryExecutionControls,
) -> Result<usize, QueryError> {
    group_size::json_bytes_controlled(values, controls)
}

#[cfg(test)]
pub(super) fn cancel_next_window_row_count(
    cancel: cassie_runtime::controls::QueryCancellationHandle,
) {
    group_size::cancel_next_chunk(cancel);
}

#[cfg(test)]
pub(super) fn clear_next_window_row_count() {
    group_size::clear_next_chunk();
}

#[path = "aggregate_exec/interval_aggregate.rs"]
mod interval_aggregate;
#[path = "aggregate_exec/modifiers.rs"]
mod modifiers;
mod ordered_set;
mod output_owner;
mod output_types;
mod regression;
mod retained_change;
#[path = "aggregate_exec/rewrite.rs"]
mod rewrite;
#[path = "aggregate_exec/state.rs"]
mod state;
#[path = "aggregate_exec/state_input.rs"]
mod state_input;
mod statistical;
pub(super) mod subtotal;
#[cfg(test)]
#[path = "aggregate_exec/tests.rs"]
mod tests;
pub(super) mod typed;
#[path = "aggregate_exec/window.rs"]
mod window;
pub(super) use window::WindowFold;
#[cfg(test)]
pub(super) use window::{observe_window_work, WindowWork};

use collection_json::AggregateOutput;
use group_keys::GroupValues;
use group_memory::GroupMemory;
use group_rows::{AggregateInput, GroupRows};
pub(super) use rewrite::{
    rewrite_aggregate_expr, rewrite_aggregate_order, rewrite_aggregate_projection,
};
use state::{AggregateAccumulator, PartialAggregateGroup};

#[cfg(test)]
type PartitionRowObserver<'a> = &'a (dyn Fn(usize) + Sync);

pub(super) struct AggregateExecutionContext<'a> {
    pub(super) plan: &'a LogicalPlan,
    pub(super) params: &'a [Value],
    pub(super) parameter_type_oids: &'a [i32],
    pub(super) search_context: Option<&'a filter::SearchContext>,
    pub(super) user_functions: &'a HashMap<String, FunctionMeta>,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) controls: &'a QueryExecutionControls,
    // Invocation-owned unit-test seam; production builds retain the existing context layout.
    #[cfg(test)]
    pub(super) after_partition_row: Option<PartitionRowObserver<'a>>,
}

#[derive(Clone)]
struct AggregateSpec {
    function: FunctionCall,
    output_names: Vec<String>,
}

pub(super) fn aggregate_query_batches(
    cassie: &Cassie,
    batches: Vec<Batch>,
    context: &AggregateExecutionContext<'_>,
) -> Result<Vec<Batch>, QueryError> {
    let types = output_types::infer(&batches, context);
    let mut output = aggregate_query_batches_inner(cassie, batches, context)?;
    output_types::attach(&mut output, &types);
    Ok(output)
}

fn aggregate_query_batches_inner(
    cassie: &Cassie,
    batches: Vec<Batch>,
    context: &AggregateExecutionContext<'_>,
) -> Result<Vec<Batch>, QueryError> {
    let input = AggregateInput::from_batches(batches, context.controls)?;
    let rows = &input.rows;
    let specs = aggregate_specs(context.plan);
    let worker_limit = aggregation_worker_limit(cassie, rows.len());
    let eligibility =
        parallel_aggregation_eligibility(context.plan, &specs, context.user_functions);
    if worker_limit > 1 && rows.len() >= batch::DEFAULT_BATCH_SIZE {
        if let Ok(()) = eligibility {
            let requested =
                worker_limit.min(partition_count(rows.len(), batch::DEFAULT_BATCH_SIZE));
            if let Some(worker_guard) = cassie.runtime.try_acquire_operator_workers(requested) {
                let workers = worker_guard.workers().min(requested);
                let partials = aggregate_partitions(rows, &specs, context, workers)?;
                if let Some(batches) =
                    merge_partial_aggregations(cassie, partials, workers, rows, &specs, context)?
                {
                    return Ok(batches);
                }
                cassie
                    .runtime
                    .record_parallel_aggregation_fallback(AGGREGATE_ROW_ORDER_FALLBACK.to_owned());
                return aggregate_serial_input(input, &specs, context);
            }
        }
    }

    let fallback_reason = if worker_limit == 1 {
        "worker-limit-one"
    } else if rows.len() < batch::DEFAULT_BATCH_SIZE {
        "small-input"
    } else {
        eligibility.err().unwrap_or("single-partition")
    };
    cassie
        .runtime
        .record_parallel_aggregation_fallback(fallback_reason.to_owned());
    aggregate_serial_input(input, &specs, context)
}

#[cfg(test)]
thread_local! {
    static SERIAL_GROUP_MUTATION_CANCEL: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
    static PARTIAL_GROUP_MUTATION_CANCEL: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
}

struct SerialGroup {
    values: GroupValues,
    rows: GroupRows,
    _signature_memory: cassie_runtime::controls::QueryMemoryReservation,
}

#[cfg(test)]
fn aggregate_query_batches_serial(
    rows: Vec<BatchRow>,
    specs: &[AggregateSpec],
    context: &AggregateExecutionContext<'_>,
) -> Result<Vec<Batch>, QueryError> {
    let input = AggregateInput::from_rows(rows, context.controls)?;
    aggregate_serial_input(input, specs, context)
}

fn aggregate_serial_input(
    input: AggregateInput,
    specs: &[AggregateSpec],
    context: &AggregateExecutionContext<'_>,
) -> Result<Vec<Batch>, QueryError> {
    let mut groups = KeyedMap::<SemanticKey, SerialGroup>::new(Some(context.controls))?;
    let grand_total = if context.plan.grouping_subtotal {
        let keys = group_keys::group_values(None, context)?;
        Some(finish_serial_group(
            keys,
            &input.rows,
            specs,
            true,
            context,
        )?)
    } else {
        None
    };

    if context.plan.group_by.is_empty() {
        // One group, which exists without any row.
        groups.insert(
            SemanticKey::default(),
            SerialGroup {
                values: GroupValues::new(context)?,
                rows: GroupRows::whole(input),
                _signature_memory: context.controls.reserve_query_memory(0)?,
            },
        )?;
        return finish_serial_groups(groups, grand_total, specs, context);
    }

    let AggregateInput { directory, rows } = input;
    for row in rows {
        check_timeout(context.controls)?;
        let group_values = group_keys::group_values(Some(&row), context)?;
        let (signature_memory, signature) =
            group_keys::group_signature(&group_values, &row, context)?;
        let group = match groups.entry(signature)? {
            Entry::Occupied(entry) => {
                drop(signature_memory);
                drop(group_values);
                entry.into_mut()
            }
            Entry::Vacant(entry) => entry.insert(SerialGroup {
                values: group_values,
                rows: GroupRows::new(context.controls)?,
                _signature_memory: signature_memory,
            }),
        };
        group.rows.push(row, context.controls)?;
        #[cfg(test)]
        SERIAL_GROUP_MUTATION_CANCEL.with(|slot| {
            if let Some(cancel) = slot.borrow_mut().take() {
                cancel.cancel();
            }
        });
        check_timeout(context.controls)?;
    }
    drop(directory);

    finish_serial_groups(groups, grand_total, specs, context)
}

fn finish_serial_groups(
    groups: KeyedMap<SemanticKey, SerialGroup>,
    grand_total: Option<BatchRow>,
    specs: &[AggregateSpec],
    context: &AggregateExecutionContext<'_>,
) -> Result<Vec<Batch>, QueryError> {
    finish_grouped_output(groups, grand_total, context.controls, |group| {
        let SerialGroup {
            values,
            rows,
            _signature_memory: signature_memory,
        } = group;
        drop(signature_memory);
        finish_serial_group(values, &rows.rows, specs, false, context)
    })
}

fn finish_grouped_output<G>(
    groups: KeyedMap<SemanticKey, G>,
    grand_total: Option<BatchRow>,
    controls: &QueryExecutionControls,
    mut finish: impl FnMut(G) -> Result<BatchRow, QueryError>,
) -> Result<Vec<Batch>, QueryError> {
    use cassie_runtime::memory::retained::{add, mul};
    use std::mem::size_of;

    let count = add(groups.len(), usize::from(grand_total.is_some()))?;
    let admission = controls.reserve_query_memory(0)?;
    let (out, slots) = cassie_runtime::memory::owned::try_reserve_vec(count, &admission)?;
    let mut output = AggregateInput {
        rows: out,
        directory: slots,
    };
    for (signature, group) in groups.into_sorted_entries()? {
        check_timeout(controls)?;
        drop(signature);
        output.rows.push(finish(group)?);
    }
    output.rows.extend(grand_total);
    let mut memory = GroupMemory::new(controls)?;
    memory.add(add(
        mul(count, size_of::<BatchRow>())?,
        mul(
            count.div_ceil(batch::DEFAULT_BATCH_SIZE),
            size_of::<Batch>(),
        )?,
    )?)?;
    let AggregateInput { directory, rows } = output;
    let rows = output_owner::retain_outputs(rows, memory, Vec::new(), controls)?;
    let batches = batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE);
    drop(directory);
    Ok(batches)
}

fn finish_serial_group(
    keys: GroupValues,
    rows: &[BatchRow],
    specs: &[AggregateSpec],
    grand_total: bool,
    context: &AggregateExecutionContext<'_>,
) -> Result<BatchRow, QueryError> {
    let mut output = collection_json::OutputRow::new_owned(keys, context.controls)?;
    for spec in specs {
        check_timeout(context.controls)?;
        let value = if spec.function.name.eq_ignore_ascii_case("grouping") {
            AggregateOutput::from_value(Value::Int64(i64::from(grand_total)))
        } else {
            evaluate_aggregate(&spec.function, rows, context)?
        };
        output.append(value, &spec.output_names)?;
    }
    output.finish_owned()
}

/// Fallback reason recorded when a merged aggregate state requires row order.
const AGGREGATE_ROW_ORDER_FALLBACK: &str = "aggregate-state-requires-row-order";

#[cfg(test)]
thread_local! {
    static MERGED_GROUP_MUTATION_CANCEL: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
}

// The map must retire before the reservations that cover its groups.
struct MergedGroups {
    groups: KeyedMap<SemanticKey, PartialAggregateGroup>,
    partition_memory: Vec<GroupMemory>,
    merged_memory: GroupMemory,
}

fn merge_partial_aggregations(
    cassie: &Cassie,
    partials: Vec<PartialAggregation>,
    workers: usize,
    rows: &[BatchRow],
    specs: &[AggregateSpec],
    context: &AggregateExecutionContext<'_>,
) -> Result<Option<Vec<Batch>>, QueryError> {
    check_timeout(context.controls)?;
    let partitions = partials.len();
    let input_rows = rows.len();
    // Worker reservations stay alive until the merged output is built: groups
    // moved into `merged` are still accounted by the partition that built
    // them, so only growth that happens during the merge is charged here.
    let mut owned = MergedGroups {
        groups: KeyedMap::<SemanticKey, PartialAggregateGroup>::new(Some(context.controls))?,
        partition_memory: Vec::with_capacity(partitions),
        merged_memory: GroupMemory::new(context.controls)?,
    };
    for partial in partials {
        check_timeout(context.controls)?;
        owned.partition_memory.push(partial.memory);
        for (signature, group) in partial.groups.into_sorted_entries()? {
            check_timeout(context.controls)?;
            match owned.groups.entry(signature)? {
                Entry::Occupied(mut entry) => {
                    let change = entry.get_mut().merge(&group)?;
                    #[cfg(test)]
                    MERGED_GROUP_MUTATION_CANCEL.with(|slot| {
                        if let Some(cancellation) = slot.borrow_mut().take() {
                            cancellation.cancel();
                        }
                    });
                    check_timeout(context.controls)?;
                    owned
                        .merged_memory
                        .add(change.after.saturating_sub(change.before))?;
                }
                Entry::Vacant(entry) => {
                    entry.insert(group);
                }
            }
        }
    }

    if owned.groups.is_empty() && context.plan.group_by.is_empty() {
        let signature = SemanticKey::default();
        let group = PartialAggregateGroup::new(Vec::new(), specs);
        owned.merged_memory.add(group_memory::partial_group_bytes(
            &signature,
            &group,
            context.controls,
        )?)?;
        owned.groups.insert(signature, group)?;
    }

    if owned
        .groups
        .values()
        .any(PartialAggregateGroup::requires_row_order)
    {
        return Ok(None);
    }

    let group_count = owned.groups.len();
    let mut out = Vec::with_capacity(group_count);
    for (_signature, group) in owned.groups.into_sorted_entries()? {
        check_timeout(context.controls)?;
        let mut values = group.group_values;
        for (spec, accumulator) in specs.iter().zip(group.accumulators) {
            let value = accumulator.finish()?;
            for name in &spec.output_names {
                values.push((name.clone().into(), value.clone()));
            }
        }
        out.push(BatchRow::new(values));
    }
    let out = output_owner::retain_outputs(
        out,
        owned.merged_memory,
        owned.partition_memory,
        context.controls,
    )?;

    check_timeout(context.controls)?;
    cassie
        .runtime
        .record_parallel_aggregation(workers, partitions, input_rows, group_count);
    Ok(Some(batch::chunk_rows(out, batch::DEFAULT_BATCH_SIZE)))
}

type PartialGroups = KeyedMap<SemanticKey, PartialAggregateGroup>;

/// One worker's partial groups together with the reservation that accounts
/// for them; the reservation must outlive the groups it covers.
struct PartialAggregation {
    groups: PartialGroups,
    memory: GroupMemory,
}

fn aggregate_partitions(
    rows: &[BatchRow],
    specs: &[AggregateSpec],
    context: &AggregateExecutionContext<'_>,
    workers: usize,
) -> Result<Vec<PartialAggregation>, QueryError> {
    let chunk_size = rows.len().div_ceil(workers).max(1);
    thread::scope(|scope| {
        rows.chunks(chunk_size)
            .map(|chunk| scope.spawn(move || aggregate_partition(chunk, specs, context)))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| {
                crate::executor::worker::join_scoped_worker(
                    handle,
                    "parallel aggregation worker panicked",
                )?
            })
            .collect::<Result<Vec<_>, QueryError>>()
    })
}

fn aggregate_partition(
    chunk: &[BatchRow],
    specs: &[AggregateSpec],
    context: &AggregateExecutionContext<'_>,
) -> Result<PartialAggregation, QueryError> {
    let mut owned = PartialAggregation {
        groups: PartialGroups::new(Some(context.controls))?,
        memory: GroupMemory::new(context.controls)?,
    };
    #[cfg(test)]
    let mut processed_rows = 0;
    for row in chunk {
        check_timeout(context.controls)?;
        let group_values = aggregate_group_values(row, context)?;
        let signature = aggregate_typed_group_signature(&group_values, row, context)?;
        let group = match owned.groups.entry(signature)? {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let group = PartialAggregateGroup::new(group_values, specs);
                owned.memory.add(group_memory::partial_group_bytes(
                    entry.key(),
                    &group,
                    context.controls,
                )?)?;
                entry.insert(group)
            }
        };
        let change = group.update(row, specs, context)?;
        #[cfg(test)]
        PARTIAL_GROUP_MUTATION_CANCEL.with(|slot| {
            if let Some(cancel) = slot.borrow_mut().take() {
                cancel.cancel();
            }
        });
        check_timeout(context.controls)?;
        owned.memory.resize(change.before, change.after)?;
        #[cfg(test)]
        if let Some(observer) = context.after_partition_row {
            processed_rows += 1;
            observer(processed_rows);
        }
    }
    Ok(owned)
}

fn aggregate_group_values(
    row: &BatchRow,
    context: &AggregateExecutionContext<'_>,
) -> Result<Vec<(ColumnName, Value)>, QueryError> {
    context
        .plan
        .group_by
        .iter()
        .map(|expr| {
            let name = ColumnName::from(group_expr_name(expr));
            if let Some(value) = state_input::stored_json_column_value(row, expr) {
                return Ok((name, value));
            }
            let value = filter::evaluate_expr_value(
                row,
                expr,
                context.params,
                context.search_context,
                context.user_functions,
                context.session,
                None,
            )?;
            Ok((name, value))
        })
        .collect::<Result<Vec<_>, QueryError>>()
}

fn aggregate_typed_group_signature(
    group_values: &[(ColumnName, Value)],
    row: &BatchRow,
    context: &AggregateExecutionContext<'_>,
) -> Result<SemanticKey, QueryError> {
    let keys = context
        .plan
        .group_by
        .iter()
        .zip(group_values)
        .map(|(expr, (_, value))| {
            crate::executor::array_order::key(
                row,
                expr,
                value,
                context.user_functions,
                Some(context.controls),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(SemanticKey::from_semantic_values(keys))
}

fn parallel_aggregation_eligibility(
    plan: &LogicalPlan,
    specs: &[AggregateSpec],
    user_functions: &HashMap<String, FunctionMeta>,
) -> Result<(), &'static str> {
    if plan.grouping_subtotal {
        return Err("grouping-sets");
    }
    if plan.distinct || !plan.distinct_on.is_empty() {
        return Err("distinct");
    }
    if plan.set.is_some() {
        return Err("set-operation");
    }
    if specs
        .iter()
        .any(|spec| spec.function.is_distinct() || !spec.function.order_by.is_empty())
    {
        return Err("aggregate-local-distinct-or-order");
    }
    if specs
        .iter()
        .any(|spec| statistical::uses_explicit_float(&spec.function))
    {
        return Err("explicit-float-statistical-row-order");
    }
    if plan
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::WindowFunction { .. }))
    {
        return Err("window-function");
    }
    if specs.iter().any(|spec| {
        !matches!(
            spec.function.name.to_ascii_lowercase().as_str(),
            "count" | "sum" | "avg" | "min" | "max" | "any_value"
        ) && boolean::state_for(&spec.function.name).is_none()
            && !crate::sql::functions::function(&spec.function.name).is_some_and(|metadata| {
                crate::sql::functions::statistical::is_statistical_function(metadata.id)
            })
    }) {
        return Err("unsupported-aggregate");
    }
    if plan
        .group_by
        .iter()
        .chain(plan.having.iter())
        .chain(plan.order.iter().map(|order| &order.expr))
        .any(|expr| !expr_supports_parallel_aggregation(expr, user_functions))
        || specs.iter().any(|spec| {
            spec.function
                .expressions()
                .any(|expr| !expr_supports_parallel_aggregation(expr, user_functions))
        })
    {
        return Err("unsupported-expression");
    }
    Ok(())
}

fn expr_supports_parallel_aggregation(
    expr: &Expr,
    user_functions: &HashMap<String, FunctionMeta>,
) -> bool {
    match expr {
        Expr::Function(function) => {
            if function.is_distinct() || !function.order_by.is_empty() {
                return false;
            }
            let name = function.name.to_ascii_lowercase();
            if user_functions.contains_key(&name) {
                return false;
            }
            if matches!(
                name.as_str(),
                "search"
                    | "search_score"
                    | "snippet"
                    | "vector_distance"
                    | "vector_score"
                    | "hybrid_score"
            ) {
                return false;
            }
            if crate::sql::functions::is_aggregate_function(&function.name)
                && !matches!(
                    name.as_str(),
                    "count" | "sum" | "avg" | "min" | "max" | "any_value"
                )
                && boolean::state_for(&function.name).is_none()
                && !crate::sql::functions::function(&function.name).is_some_and(|metadata| {
                    crate::sql::functions::statistical::is_statistical_function(metadata.id)
                })
            {
                return false;
            }
        }
        Expr::Exists(_) | Expr::Subquery(_) => return false,
        _ => {}
    }
    expr.all_children(|child| expr_supports_parallel_aggregation(child, user_functions))
}

fn aggregate_specs(plan: &LogicalPlan) -> Vec<AggregateSpec> {
    let mut specs = Vec::<AggregateSpec>::new();
    for item in &plan.projection {
        match item {
            SelectItem::Function { function, alias }
                if crate::sql::functions::is_aggregate_function(&function.name) =>
            {
                register_aggregate_spec(&mut specs, function, alias.clone());
            }
            SelectItem::Function { function, .. } => {
                for arg in function.expressions() {
                    collect_aggregate_specs_from_expr(arg, &mut specs);
                }
            }
            SelectItem::Expr { expr, .. } => collect_aggregate_specs_from_expr(expr, &mut specs),
            SelectItem::WindowFunction { function, .. } => {
                for expression in crate::sql::functions::window_inputs(function) {
                    collect_aggregate_specs_from_expr(expression, &mut specs);
                }
            }
            SelectItem::Wildcard | SelectItem::Column { .. } => {}
        }
    }
    if let Some(having) = &plan.having {
        collect_aggregate_specs_from_expr(having, &mut specs);
    }
    for expr in plan
        .order
        .iter()
        .map(|order| &order.expr)
        .chain(&plan.distinct_on)
    {
        collect_aggregate_specs_from_expr(expr, &mut specs);
    }
    specs
}

fn register_aggregate_spec(
    specs: &mut Vec<AggregateSpec>,
    function: &FunctionCall,
    alias: Option<String>,
) {
    if !crate::sql::functions::is_aggregate_function(&function.name) {
        return;
    }
    let signature = aggregate_signature(function);
    let output_name = alias.unwrap_or_else(|| function.name.clone());
    if let Some(existing) = specs
        .iter_mut()
        .find(|spec| aggregate_signature(&spec.function) == signature)
    {
        if !existing.output_names.contains(&output_name) {
            existing.output_names.push(output_name);
        }
        return;
    }
    let mut output_names = vec![function.name.clone()];
    for name in [output_name, signature] {
        if !output_names.contains(&name) {
            output_names.push(name);
        }
    }
    specs.push(AggregateSpec {
        function: function.clone(),
        output_names,
    });
}

fn collect_aggregate_specs_from_expr(expr: &Expr, specs: &mut Vec<AggregateSpec>) {
    match expr {
        Expr::Function(function)
            if crate::sql::functions::is_aggregate_function(&function.name) =>
        {
            register_aggregate_spec(specs, function, None);
        }
        Expr::Exists(_) => {}
        _ => expr.for_each_child(|child| collect_aggregate_specs_from_expr(child, specs)),
    }
}

fn evaluate_aggregate(
    function: &FunctionCall,
    rows: &[BatchRow],
    context: &AggregateExecutionContext<'_>,
) -> Result<AggregateOutput, QueryError> {
    let name = function.name.to_ascii_lowercase();
    if ordered_set::is_ordered_set(function) {
        return ordered_set::evaluate(function, rows, context);
    }
    if crate::sql::functions::function(&function.name).is_some_and(|metadata| {
        matches!(
            metadata.id,
            crate::sql::functions::FunctionId::CollectionAggregate(_)
        )
    }) {
        return modifiers::evaluate_owned(function, rows, context);
    }
    if crate::sql::functions::function(&function.name).is_some_and(|metadata| {
        matches!(
            metadata.id,
            crate::sql::functions::FunctionId::CollectionAggregate(_)
        )
    }) {
        return modifiers::evaluate_owned(function, rows, context);
    }
    let is_string_aggregate = crate::sql::functions::function(&function.name)
        .is_some_and(|metadata| metadata.id == crate::sql::functions::FunctionId::StringAgg);
    let is_bitwise_aggregate = bitwise::state_for(function).is_some();
    let is_any_value_aggregate = crate::sql::functions::function(&function.name)
        .is_some_and(|metadata| metadata.id == crate::sql::functions::FunctionId::AnyValue);
    if matches!(name.as_str(), "count" | "sum" | "avg" | "min" | "max")
        || is_string_aggregate
        || is_bitwise_aggregate
        || is_any_value_aggregate
        || boolean::state_for(&function.name).is_some()
        || crate::sql::functions::function(&function.name).is_some_and(|metadata| {
            crate::sql::functions::regression::is_regression_function(metadata.id)
        })
        || crate::sql::functions::function(&function.name).is_some_and(|metadata| {
            crate::sql::functions::statistical::is_statistical_function(metadata.id)
        })
        || crate::sql::functions::function(&function.name).is_some_and(|metadata| {
            matches!(
                metadata.id,
                crate::sql::functions::FunctionId::CollectionAggregate(_)
            )
        })
    {
        AggregateAccumulator::evaluate_owned(function, rows, context)
    } else {
        Ok(AggregateOutput::from_value(Value::Null))
    }
}

pub(super) fn evaluate_window_aggregate<'a>(
    function: &crate::sql::ast::WindowFunctionCall,
    rows: impl IntoIterator<Item = &'a BatchRow>,
    params: &[Value],
    controls: &QueryExecutionControls,
    output: &filter::EvaluationMemory,
    evaluate: impl Fn(&BatchRow, &Expr, &filter::EvaluationMemory) -> Result<Value, QueryError>,
) -> Result<Value, QueryError> {
    window::evaluate(function, rows, params, controls, output, evaluate)
}

fn aggregation_worker_limit(cassie: &Cassie, row_count: usize) -> usize {
    cassie
        .runtime
        .limits()
        .parallel_aggregation_workers
        .max(1)
        .min(partition_count(row_count, batch::DEFAULT_BATCH_SIZE))
}

fn partition_count(row_count: usize, partition_size: usize) -> usize {
    row_count.div_ceil(partition_size).max(1)
}
