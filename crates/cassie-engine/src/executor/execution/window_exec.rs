use std::cmp::Ordering as CmpOrdering;
use std::collections::HashMap;

use crate::app::CassieSession;
use crate::catalog::FunctionMeta;
use crate::executor::batch::{self, Batch, BatchRow};
use crate::executor::filter;
use crate::executor::semantic::{SemanticKey, SemanticValue};
use crate::sql::ast::{
    NullsOrder, SelectItem, SortDirection, WindowFrame, WindowFrameBound, WindowFrameExclusion,
    WindowFrameUnit, WindowFunctionCall,
};
use crate::types::{ColumnName, Value};
use cassie_runtime::controls::QueryExecutionControls;

use super::{check_timeout, QueryError};

mod admitted;
mod aggregate;
mod exists;
mod keys;
#[cfg(test)]
mod keys_owner_tests;
mod linear_fold;
mod partition;
#[cfg(test)]
mod partition_tests;
pub(super) mod projected_frames;
mod stable_order;
use admitted::AdmittedWindowBuffer;
use keys::{
    compare_window_sort_keys, compare_window_sort_parts, window_peer_key, window_sort_key,
    WindowSortKey, WindowSortPart,
};
use partition::{build as partition_window_rows, WindowPartitions};
mod range;
mod ranking;
use range::frame_range_bounds;
mod typed;
mod value_functions;
pub(super) use exists::apply_resolving;

#[derive(Clone, Copy)]
pub(super) struct DirectWindowSource<'a> {
    pub(super) catalog: &'a crate::catalog::Catalog,
    pub(super) collection: &'a str,
}

#[cfg(test)]
pub(super) fn apply_window_functions(
    batches: Vec<Batch>,
    projection: &[SelectItem],
    params: &[Value],
    search_context: Option<&filter::SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    apply_window_functions_with_source(
        (batches, None),
        projection,
        params,
        search_context,
        user_functions,
        session,
        controls,
    )
}

pub(super) fn apply_window_functions_with_source(
    (batches, source): (Vec<Batch>, Option<DirectWindowSource<'_>>),
    projection: &[SelectItem],
    params: &[Value],
    search_context: Option<&filter::SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    typed::apply(
        batches,
        projection,
        source,
        &WindowExecutionContext {
            params,
            search_context,
            user_functions,
            session,
            controls,
            evaluate: None,
            output_memory: None,
        },
    )
}

fn apply_scalar_window_functions(
    batches: Vec<Batch>,
    projection: &[SelectItem],
    source: Option<DirectWindowSource<'_>>,
    context: &WindowExecutionContext<'_>,
) -> Result<Vec<Batch>, QueryError> {
    check_timeout(context.controls)?;
    let windows = collect_window_functions(projection);
    if windows.is_empty() {
        return Ok(batches);
    }

    let mut rows = batch::flatten_batches(batches);
    let _rows_memory = context
        .controls
        .reserve_query_memory(batch_rows_bytes(&rows, context.controls)?)?;
    for (window_index, function, alias) in windows {
        let output_name = crate::executor::projection::window_value_key(window_index);
        apply_single_window(
            &mut rows,
            function,
            &output_name,
            alias.as_deref().unwrap_or(function.name.as_str()),
            source,
            context,
        )?;
    }

    Ok(batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE))
}

type PhaseEvaluator<'a> =
    dyn Fn(&BatchRow, &crate::sql::ast::Expr) -> Result<Value, QueryError> + 'a;
type OwnedPhaseEvaluator<'a> = dyn Fn(&BatchRow, &crate::sql::ast::Expr, &filter::EvaluationMemory) -> Result<Value, QueryError>
    + 'a;

struct PhaseEvaluators<'a> {
    ordinary: &'a PhaseEvaluator<'a>,
    owned: &'a OwnedPhaseEvaluator<'a>,
}

#[derive(Clone, Copy)]
struct WindowExecutionContext<'a> {
    params: &'a [Value],
    search_context: Option<&'a filter::SearchContext>,
    user_functions: &'a HashMap<String, FunctionMeta>,
    session: Option<&'a CassieSession>,
    controls: &'a QueryExecutionControls,
    evaluate: Option<&'a PhaseEvaluators<'a>>,
    output_memory: Option<&'a filter::EvaluationMemory>,
}

fn collect_window_functions(
    projection: &[SelectItem],
) -> Vec<(usize, &WindowFunctionCall, &Option<String>)> {
    let mut window_index = 0;
    projection
        .iter()
        .filter_map(|item| match item {
            SelectItem::WindowFunction { function, alias } => {
                let index = window_index;
                window_index += 1;
                Some((index, function, alias))
            }
            _ => None,
        })
        .collect()
}

fn apply_single_window(
    rows: &mut [BatchRow],
    function: &WindowFunctionCall,
    output_name: &str,
    output_alias: &str,
    source: Option<DirectWindowSource<'_>>,
    context: &WindowExecutionContext<'_>,
) -> Result<(), QueryError> {
    let function_name = validated_window_function_name(function)?;
    let mut partitions = partition_window_rows(rows, function, context)?;
    let linear = linear_fold::select(rows, function, source, context)?;
    let mut evaluate = |context: &WindowExecutionContext<'_>| {
        evaluate_window_values(
            rows,
            function,
            &function_name,
            &mut partitions,
            linear,
            context,
        )
    };
    let (values, mut values_memory) = if linear.is_some() {
        evaluate(context)?
    } else {
        aggregate::with_inputs_once(function, context, evaluate)?
    };
    drop(partitions);
    values_memory.try_grow(
        values.len().saturating_mul(
            std::mem::size_of::<(ColumnName, Value)>()
                .saturating_add(output_name.len())
                .saturating_add(std::mem::size_of::<(String, usize)>())
                .saturating_add(output_alias.len()),
        ),
    )?;
    let data_type = match function_name.as_str() {
        "ntile" => crate::types::DataType::Int,
        "percent_rank" | "cume_dist" => crate::types::DataType::Float,
        "first_value" | "last_value" | "lag" | "lead" | "nth_value" => rows
            .first()
            .zip(function.args.first())
            .and_then(|(row, expr)| {
                crate::executor::array_order::expression_type(row, expr, context.user_functions)
            })
            .unwrap_or(crate::types::DataType::Null),
        _ if aggregate::selected(function) => aggregate::data_type(rows, function, context),
        _ => crate::types::DataType::BigInt,
    };
    values_memory.try_grow(aggregate::metadata_bytes(rows, &data_type)?)?;
    values_memory.try_grow(
        std::mem::size_of::<cassie_runtime::controls::QueryMemoryReservation>()
            + 2 * std::mem::size_of::<usize>(),
    )?;
    let values_memory = std::sync::Arc::new(values_memory);
    append_window_values(rows, output_name, output_alias, values, &data_type)?;
    for row in rows {
        row.attach_operator_memory(context.controls, std::sync::Arc::clone(&values_memory))?;
    }
    Ok(())
}

fn batch_rows_bytes(
    rows: &[BatchRow],
    controls: &QueryExecutionControls,
) -> Result<usize, QueryError> {
    let mut bytes = 0;
    for row in rows {
        controls.check_interruption()?;
        let size = super::aggregate_exec::window_row_entry_bytes(row.entries(), controls)?;
        bytes = add_window_row_bytes(bytes, size)?;
    }
    controls.check_interruption()?;
    let metadata = batch::row_type_bytes_controlled(rows, controls)?;
    controls.check_interruption()?;
    add_window_row_bytes(bytes, metadata)
}

fn add_window_row_bytes(left: usize, right: usize) -> Result<usize, QueryError> {
    cassie_runtime::memory::retained::add(left, right).map_err(Into::into)
}

fn validated_window_function_name(function: &WindowFunctionCall) -> Result<String, QueryError> {
    let function_name = function.name.to_ascii_lowercase();
    let function_name = function_name
        .strip_prefix("pg_catalog.")
        .unwrap_or(&function_name)
        .to_owned();
    if aggregate::selected(function) {
        return Ok(function_name);
    }
    if matches!(
        function_name.as_str(),
        "row_number"
            | "rank"
            | "dense_rank"
            | "percent_rank"
            | "cume_dist"
            | "ntile"
            | "lag"
            | "lead"
            | "first_value"
            | "last_value"
            | "nth_value"
            | "count"
            | "sum"
            | "bool_and"
            | "bool_or"
            | "var_pop"
            | "var_samp"
            | "variance"
            | "stddev_pop"
            | "stddev_samp"
            | "stddev"
    ) {
        return Ok(function_name);
    }
    Err(QueryError::General(format!(
        "unsupported window function '{}'",
        function.name
    )))
}

fn evaluate_window_values(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    function_name: &str,
    partitions: &mut WindowPartitions,
    linear: Option<linear_fold::Plan>,
    context: &WindowExecutionContext<'_>,
) -> Result<(Vec<Value>, cassie_runtime::controls::QueryMemoryReservation), QueryError> {
    let memory = filter::EvaluationMemory::new(context.controls)?;
    memory.grow(cassie_runtime::memory::retained::mul(
        rows.len(),
        std::mem::size_of::<Value>(),
    )?)?;
    let context = WindowExecutionContext {
        output_memory: Some(&memory),
        ..*context
    };
    let mut values = vec![Value::Null; rows.len()];
    for partition in partitions.values_mut() {
        check_timeout(context.controls)?;
        ranking::evaluate_partition(
            rows,
            function,
            function_name,
            &mut partition.indices,
            &mut values,
            linear,
            &context,
        )?;
    }
    Ok((values, memory.into_reservation()))
}

fn sort_partition(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    indices: &mut [usize],
    context: &WindowExecutionContext<'_>,
) -> Result<WindowSortOrder, QueryError> {
    sort_partition_observing_order(rows, function, indices, context, |_| {})
}

#[cfg(test)]
fn sort_partition_observing(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    indices: &mut [usize],
    context: &WindowExecutionContext<'_>,
    mut observe_key: impl FnMut(usize),
) -> Result<(), QueryError> {
    let _ = sort_partition_observing_order(rows, function, indices, context, &mut observe_key)?;
    Ok(())
}

struct WindowSortOrder {
    keyed: AdmittedWindowBuffer<(WindowSortKey, usize)>,
    order: AdmittedWindowBuffer<usize>,
}

impl WindowSortOrder {
    fn peer_key(&self, position: usize) -> &WindowSortKey {
        &self.keyed.values[self.order.values[position]].0
    }
}

fn sort_partition_observing_order(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    indices: &mut [usize],
    context: &WindowExecutionContext<'_>,
    mut observe_key: impl FnMut(usize),
) -> Result<WindowSortOrder, QueryError> {
    let mut keyed = AdmittedWindowBuffer::new(indices.len(), context.controls)?;
    for (position, index) in indices.iter().enumerate() {
        check_timeout(context.controls)?;
        let key = window_sort_key(&rows[*index], &function.order_by, context)?;
        keyed.values.push((key, *index));
        observe_key(position);
        check_timeout(context.controls)?;
    }
    let order = stable_order::order_by(keyed.values.len(), context.controls, |left, right| {
        Ok(compare_window_sort_keys(
            &keyed.values[left].0,
            &keyed.values[right].0,
        ))
    })?;
    for (target, position) in indices.iter_mut().zip(&order.values) {
        *target = keyed.values[*position].1;
    }
    Ok(WindowSortOrder { keyed, order })
}

#[derive(Clone, Copy)]
struct WindowValuePosition<'a> {
    position: usize,
    rank: i64,
    dense_rank: i64,
    peer_end: usize,
    partition_len: usize,
    ntile_buckets: Option<usize>,
    frame: &'a WindowFrame,
}

fn window_value_at(
    value_position: WindowValuePosition<'_>,
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    function_name: &str,
    indices: &[usize],
    context: &WindowExecutionContext<'_>,
) -> Result<Value, QueryError> {
    match function_name {
        "row_number" => Ok(Value::Int64(
            i64::try_from(value_position.position + 1).unwrap_or(i64::MAX),
        )),
        "rank" => Ok(Value::Int64(value_position.rank)),
        "dense_rank" => Ok(Value::Int64(value_position.dense_rank)),
        "percent_rank" => ranking::percent_rank_value(value_position),
        "cume_dist" => ranking::cume_dist_value(value_position),
        "ntile" => ranking::ntile_value_at(value_position),
        "lag" => value_functions::offset_window_arg_value(
            value_position.position,
            indices,
            rows,
            function,
            false,
            context,
        ),
        "lead" => value_functions::offset_window_arg_value(
            value_position.position,
            indices,
            rows,
            function,
            true,
            context,
        ),
        "first_value" => framed_window_arg_value(
            value_position.position,
            indices,
            rows,
            function,
            value_position.frame,
            true,
            context,
        ),
        "last_value" => framed_window_arg_value(
            value_position.position,
            indices,
            rows,
            function,
            value_position.frame,
            false,
            context,
        ),
        "nth_value" => value_functions::nth_window_arg_value(
            value_position.position,
            indices,
            rows,
            function,
            value_position.frame,
            context,
        ),
        _ if aggregate::selected(function) => {
            let positions = if default_peer_frame(function) {
                frame_prefix(value_position.peer_end, context.controls)?
            } else {
                frame_positions(
                    value_position.position,
                    indices,
                    rows,
                    function,
                    value_position.frame,
                    context,
                )?
            };
            aggregate::evaluate(
                positions.iter().map(|position| &rows[indices[*position]]),
                function,
                context,
            )
        }

        _ => Ok(Value::Null),
    }
}

fn default_peer_frame(function: &WindowFunctionCall) -> bool {
    function.frame.is_none() && !function.order_by.is_empty()
}

fn frame_prefix(
    end: usize,
    controls: &QueryExecutionControls,
) -> Result<FramePositions, QueryError> {
    let admission = controls.reserve_query_memory(0)?;
    let (mut positions, memory) = cassie_runtime::memory::owned::try_reserve_vec(end, &admission)?;
    for position in 0..end {
        controls.check_interruption()?;
        positions.push(position);
    }
    Ok(FramePositions {
        positions,
        _memory: memory,
    })
}

/// The explicit frame, or PostgreSQL's default `RANGE BETWEEN UNBOUNDED
/// PRECEDING AND CURRENT ROW` (through the last ORDER BY peer), which covers
/// the whole partition when there is no ORDER BY.
fn effective_window_frame(function: &WindowFunctionCall) -> WindowFrame {
    function.frame.clone().unwrap_or(WindowFrame {
        unit: WindowFrameUnit::Range,
        start: WindowFrameBound::UnboundedPreceding,
        end: if function.order_by.is_empty() {
            WindowFrameBound::UnboundedFollowing
        } else {
            WindowFrameBound::CurrentRow
        },
        exclusion: WindowFrameExclusion::NoOthers,
        offsets: None,
    })
}

fn framed_window_arg_value(
    position: usize,
    indices: &[usize],
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    frame: &WindowFrame,
    first: bool,
    context: &WindowExecutionContext<'_>,
) -> Result<Value, QueryError> {
    let positions = frame_positions(position, indices, rows, function, frame, context)?;
    let Some(target) = (if first {
        positions.first()
    } else {
        positions.last()
    }) else {
        return Ok(Value::Null);
    };
    window_arg_value(Some(indices[*target]), rows, function, context)
}

struct FramePositions {
    positions: Vec<usize>,
    _memory: cassie_runtime::controls::QueryMemoryReservation,
}

impl std::ops::Deref for FramePositions {
    type Target = [usize];

    fn deref(&self) -> &Self::Target {
        &self.positions
    }
}

fn frame_positions(
    position: usize,
    indices: &[usize],
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    frame: &WindowFrame,
    context: &WindowExecutionContext<'_>,
) -> Result<FramePositions, QueryError> {
    context.controls.check_interruption()?;
    let bounds = match frame.unit {
        WindowFrameUnit::Rows => frame_row_bounds(position, indices.len(), frame),
        WindowFrameUnit::Groups => {
            frame_group_bounds(position, indices, rows, function, frame, context)?
        }
        WindowFrameUnit::Range => {
            frame_range_bounds(position, indices, rows, function, frame, context)?
        }
    };
    let Some((start, end)) = bounds else {
        return Ok(FramePositions {
            positions: Vec::new(),
            _memory: context.controls.reserve_query_memory(0)?,
        });
    };
    let count = end
        .checked_sub(start)
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| {
            cassie_runtime::CassieError::ResourceLimit("window frame size overflow".into())
        })?;
    let admission = context.controls.reserve_query_memory(0)?;
    let (mut positions, memory) =
        cassie_runtime::memory::owned::try_reserve_vec(count, &admission)?;
    let current_key = window_peer_key(&rows[indices[position]], &function.order_by, context)?;
    for candidate in start..=end {
        context.controls.check_interruption()?;
        let is_current = candidate == position;
        let is_peer =
            window_peer_key(&rows[indices[candidate]], &function.order_by, context)? == current_key;
        if match frame.exclusion {
            WindowFrameExclusion::NoOthers => true,
            WindowFrameExclusion::CurrentRow => !is_current,
            WindowFrameExclusion::Group => !is_peer,
            WindowFrameExclusion::Ties => !is_peer || is_current,
        } {
            positions.push(candidate);
        }
        #[cfg(test)]
        frame_resource_tests::after_candidate();
    }
    context.controls.check_interruption()?;
    Ok(FramePositions {
        positions,
        _memory: memory,
    })
}

struct PeerGroups {
    groups: Vec<(usize, usize)>,
    _memory: cassie_runtime::controls::QueryMemoryReservation,
}

impl std::ops::Deref for PeerGroups {
    type Target = [(usize, usize)];

    fn deref(&self) -> &Self::Target {
        &self.groups
    }
}

fn peer_groups(
    indices: &[usize],
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    context: &WindowExecutionContext<'_>,
) -> Result<PeerGroups, QueryError> {
    context.controls.check_interruption()?;
    let admission = context.controls.reserve_query_memory(0)?;
    let (mut groups, memory) =
        cassie_runtime::memory::owned::try_reserve_vec(indices.len(), &admission)?;
    let mut start = 0;
    for position in 1..indices.len() {
        context.controls.check_interruption()?;
        let previous = window_peer_key(&rows[indices[position - 1]], &function.order_by, context)?;
        let current = window_peer_key(&rows[indices[position]], &function.order_by, context)?;
        if previous != current {
            groups.push((start, position - 1));
            start = position;
        }
        #[cfg(test)]
        frame_resource_tests::after_candidate();
    }
    context.controls.check_interruption()?;
    if !indices.is_empty() {
        groups.push((start, indices.len() - 1));
    }
    Ok(PeerGroups {
        groups,
        _memory: memory,
    })
}

fn frame_group_bounds(
    position: usize,
    indices: &[usize],
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    frame: &WindowFrame,
    context: &WindowExecutionContext<'_>,
) -> Result<Option<(usize, usize)>, QueryError> {
    let groups = peer_groups(indices, rows, function, context)?;
    let current = groups
        .iter()
        .position(|(start, end)| (*start..=*end).contains(&position))
        .ok_or_else(|| QueryError::General("window peer group is missing".to_string()))?;
    let group_frame = WindowFrame {
        unit: WindowFrameUnit::Rows,
        start: frame.start,
        end: frame.end,
        exclusion: WindowFrameExclusion::NoOthers,
        offsets: None,
    };
    Ok(frame_row_bounds(current, groups.len(), &group_frame)
        .map(|(start, end)| (groups[start].0, groups[end].1)))
}

fn frame_row_bounds(
    position: usize,
    partition_len: usize,
    frame: &WindowFrame,
) -> Option<(usize, usize)> {
    if partition_len == 0 {
        return None;
    }
    let start = resolve_frame_bound(frame.start, position, partition_len);
    let end = resolve_frame_bound(frame.end, position, partition_len);
    let partition_len = i128::try_from(partition_len).ok()?;
    if start > end || start >= partition_len || end < 0 {
        return None;
    }
    let start = usize::try_from(start.max(0)).ok()?;
    let end = usize::try_from(end.min(partition_len - 1)).ok()?;
    Some((start, end))
}

fn resolve_frame_bound(bound: WindowFrameBound, position: usize, partition_len: usize) -> i128 {
    let position = i128::try_from(position).unwrap_or(i128::MAX);
    let partition_len = i128::try_from(partition_len).unwrap_or(i128::MAX);
    match bound {
        WindowFrameBound::UnboundedPreceding => 0,
        WindowFrameBound::Preceding(offset) => position - i128::from(offset),
        WindowFrameBound::CurrentRow => position,
        WindowFrameBound::Following(offset) => position + i128::from(offset),
        WindowFrameBound::UnboundedFollowing => partition_len,
    }
}

fn append_window_values(
    rows: &mut [BatchRow],
    output_name: &str,
    output_alias: &str,
    values: Vec<Value>,
    data_type: &crate::types::DataType,
) -> Result<(), QueryError> {
    let types: Option<std::sync::Arc<Vec<crate::types::DataType>>> = rows.first().and_then(|row| {
        if row.data_types().is_empty() && !data_type.travels_with_rows() {
            return None;
        }
        let mut types = row.data_types().to_vec();
        types.resize(row.entries().len(), crate::types::DataType::Null);
        types.push(data_type.clone());
        Some(types.into())
    });
    let mut column = batch::ColumnAppender::new(output_name, output_alias);
    for (row, value) in rows.iter_mut().zip(values) {
        column.append(row, value)?;
        if let Some(types) = &types {
            row.set_data_types(types.clone());
        }
    }
    Ok(())
}

fn window_arg_value(
    index: Option<usize>,
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    context: &WindowExecutionContext<'_>,
) -> Result<Value, QueryError> {
    let Some(index) = index else {
        return Ok(Value::Null);
    };
    let Some(expr) = function.args.first() else {
        return Ok(Value::Null);
    };
    evaluate_window_expr(&rows[index], expr, context)
}

fn evaluate_window_expr(
    row: &BatchRow,
    expression: &crate::sql::ast::Expr,
    context: &WindowExecutionContext<'_>,
) -> Result<Value, QueryError> {
    if let Some(evaluate) = context.evaluate {
        return (evaluate.ordinary)(row, expression);
    }
    filter::evaluate_expr_value(
        row,
        expression,
        context.params,
        context.search_context,
        context.user_functions,
        context.session,
        None,
    )
}

fn evaluate_owned_window_expr(
    row: &BatchRow,
    expression: &crate::sql::ast::Expr,
    memory: &filter::EvaluationMemory,
    context: &WindowExecutionContext<'_>,
) -> Result<Value, QueryError> {
    if let Some(evaluate) = context.evaluate {
        return (evaluate.owned)(row, expression, memory);
    }
    let projection = filter::evaluation::ProjectionValueContext {
        params: context.params,
        search: context.search_context,
        functions: context.user_functions,
        session: context.session,
        resolver: None,
    };
    filter::evaluation::evaluate_projection_value_with_owners(
        row,
        expression,
        &projection,
        context.controls,
        Some(memory),
        Some(memory),
    )
}

#[cfg(test)]
mod typed_tests;

#[cfg(test)]
mod frame_resource_tests;

#[cfg(test)]
mod linear_fold_tests;

#[cfg(test)]
mod qualification_tests;

#[cfg(test)]
mod statistical_tests;

#[cfg(test)]
#[path = "window_exec/row_size_tests.rs"]
mod row_size_tests;
