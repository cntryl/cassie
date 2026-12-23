//! Selected blocking windows; all eligibility precedes typed conversion.
use std::mem::size_of;
use std::sync::Arc;

use super::{
    apply_scalar_window_functions, batch, check_timeout, collect_window_functions,
    compare_window_sort_parts, frame_row_bounds, Batch, BatchRow, DirectWindowSource, QueryError,
    SelectItem, SemanticValue, Value, WindowExecutionContext, WindowFrameExclusion,
    WindowFrameUnit, WindowFunctionCall, WindowSortPart,
};
#[cfg(test)]
use super::{HashMap, SortDirection};
use crate::executor::sort::accounting;
use crate::executor::typed_batch::{relational_diagnostics, row_bridge, Cell, TypedBatch};
use crate::sql::ast::Expr;
use crate::types::{ColumnName, DataType};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul, value_clone_bytes};

struct Selection {
    partition: Vec<usize>,
    order: Vec<usize>,
    payload: Option<usize>,
}

struct Keys {
    partition: Vec<SemanticValue>,
    order: Vec<WindowSortPart>,
}

#[derive(Clone, Copy)]
enum Target {
    Null,
    Rank(i64),
    Row(usize),
}

pub(super) fn apply(
    batches: Vec<Batch>,
    projection: &[SelectItem],
    source: Option<DirectWindowSource<'_>>,
    context: &WindowExecutionContext<'_>,
) -> Result<Vec<Batch>, QueryError> {
    check_timeout(context.controls)?;
    if !projection
        .iter()
        .any(|item| matches!(item, SelectItem::WindowFunction { .. }))
    {
        return Ok(batches);
    }
    if let Some(boundary) = boundary(projection, context.controls) {
        return scalar(batches, projection, source, context, boundary);
    }
    if batches.iter().all(Vec::is_empty) {
        relational_diagnostics::publish("window", "empty_relation");
        return Ok(Vec::new());
    }
    let (mut rows, mut backing) = flatten(batches, context.controls)?;
    backing.try_grow(input_bytes(&rows, projection)?)?;
    let windows = collect_window_functions(projection);
    let mut selections = Vec::with_capacity(windows.len());
    for (_, function, _) in &windows {
        let Some(selection) = select(&rows, function, context.controls)? else {
            return scalar(
                vec![rows],
                projection,
                source,
                context,
                "scalar_expression_window",
            );
        };
        selections.push(selection);
    }
    // Only the fully selected projection consumes native input; failures never retry scalar.
    let backing = Arc::new(backing);
    let mut attacher = batch::LeaseAttacher::new(context.controls, backing);
    for row in &mut rows {
        attacher.attach(row)?;
    }
    let mut native = true;
    let mut payload = false;
    for ((window_index, function, alias), selection) in windows.iter().zip(&selections) {
        let typed = apply_one(
            &mut rows,
            *window_index,
            function,
            alias.as_deref().unwrap_or(function.name.as_str()),
            selection,
            context,
        )?;
        native &= typed;
        payload |= selection.payload.is_some();
    }
    let output = chunk(rows, context.controls)?;
    check_timeout(context.controls)?;
    relational_diagnostics::publish(
        "window",
        match (native, payload) {
            (true, false) => "native_primitive_keys",
            (true, true) => "native_primitive_keys_scalar_backed_payload",
            (false, false) => "bounded_semantic_keys",
            (false, true) => "bounded_semantic_keys_scalar_backed_payload",
        },
    );
    Ok(output)
}

fn scalar(
    batches: Vec<Batch>,
    projection: &[SelectItem],
    source: Option<DirectWindowSource<'_>>,
    context: &WindowExecutionContext<'_>,
    path: &'static str,
) -> Result<Vec<Batch>, QueryError> {
    let output = apply_scalar_window_functions(batches, projection, source, context)?;
    relational_diagnostics::publish("window", path);
    Ok(output)
}

fn kind(function: &WindowFunctionCall) -> Option<&'static str> {
    [
        "row_number",
        "rank",
        "dense_rank",
        "lag",
        "lead",
        "first_value",
        "last_value",
    ]
    .into_iter()
    .find(|name| function.name.eq_ignore_ascii_case(name))
}

fn boundary(projection: &[SelectItem], controls: &QueryExecutionControls) -> Option<&'static str> {
    if controls.uses_relational_cte_boundary() {
        return Some("scalar_cte_materialization");
    }
    for item in projection {
        let SelectItem::WindowFunction { function, .. } = item else {
            continue;
        };
        let Some(name) = kind(function) else {
            return Some("scalar_expression_window");
        };
        if function.frame.as_ref().is_some_and(|frame| {
            frame.unit != WindowFrameUnit::Rows || frame.exclusion != WindowFrameExclusion::NoOthers
        }) {
            return Some("scalar_window_frame");
        }
        let value = matches!(name, "first_value" | "last_value" | "lag" | "lead");
        if (value && (function.args.len() != 1 || !matches!(function.args[0], Expr::Column(_))))
            || (!value && !function.args.is_empty())
            || function
                .partition_by
                .iter()
                .any(|expr| !matches!(expr, Expr::Column(_)))
            || function
                .order_by
                .iter()
                .any(|order| !matches!(order.expr, Expr::Column(_)))
        {
            return Some("scalar_expression_window");
        }
    }
    None
}

fn flatten(
    batches: Vec<Batch>,
    controls: &QueryExecutionControls,
) -> Result<(Vec<BatchRow>, QueryMemoryReservation), QueryError> {
    let count = batches
        .iter()
        .try_fold(0, |count, batch| add(count, batch.len()))?;
    // The rows' own leases cover the directories this one replaces, and this
    // one is drained while the output's batches fill.
    let bytes = add(
        mul(count, size_of::<BatchRow>())?,
        mul(
            count.div_ceil(batch::DEFAULT_BATCH_SIZE),
            size_of::<Batch>(),
        )?,
    )?;
    let memory = controls.reserve_query_memory(add(
        bytes,
        size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>(),
    )?)?;
    let mut rows = Vec::with_capacity(count);
    for row in batches.into_iter().flatten() {
        check_timeout(controls)?;
        rows.push(row);
    }
    Ok((rows, memory))
}

fn input_bytes(
    rows: &[BatchRow],
    projection: &[SelectItem],
) -> Result<usize, cassie_runtime::CassieError> {
    let mut bytes = 0;
    for item in projection {
        if let SelectItem::WindowFunction { function, .. } = item {
            bytes = add(bytes, size_of::<Selection>() + 2 * size_of::<usize>())?;
            for expr in function
                .partition_by
                .iter()
                .chain(function.order_by.iter().map(|order| &order.expr))
                .chain(&function.args)
                .chain(function.filter.as_deref())
            {
                if let Expr::Column(name) = expr {
                    // One row resolves the name at a time.
                    bytes = add(bytes, add(512, mul(name.len(), 32)?)?)?;
                }
                bytes = add(bytes, size_of::<usize>())?;
            }
        }
    }
    for row in rows {
        let body = row.unleased_body_bytes()?;
        if body > 0 {
            bytes = add(bytes, add(body, row.pending_lookup_bytes()?)?)?;
        }
    }
    Ok(bytes)
}

fn column(
    rows: &[BatchRow],
    expr: &Expr,
    controls: &QueryExecutionControls,
) -> Result<Option<usize>, QueryError> {
    let Expr::Column(name) = expr else {
        return Ok(None);
    };
    let mut previous = None;
    for row in rows {
        check_timeout(controls)?;
        let Some(value) = row.get(name) else {
            return Ok(None);
        };
        let Some(index) = row
            .entries()
            .iter()
            .position(|(_, cell)| std::ptr::eq(cell, value))
        else {
            return Ok(None);
        };
        if previous.is_some_and(|previous| previous != index) {
            return Ok(None);
        }
        previous = Some(index);
    }
    Ok(previous)
}

fn select(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    controls: &QueryExecutionControls,
) -> Result<Option<Selection>, QueryError> {
    let mut partition = Vec::with_capacity(function.partition_by.len());
    let mut order = Vec::with_capacity(function.order_by.len());
    for expr in &function.partition_by {
        let Some(index) = column(rows, expr, controls)? else {
            return Ok(None);
        };
        partition.push(index);
    }
    for item in &function.order_by {
        let Some(index) = column(rows, &item.expr, controls)? else {
            return Ok(None);
        };
        order.push(index);
    }
    let payload = if let Some(expr) = function.args.first() {
        let Some(index) = column(rows, expr, controls)? else {
            return Ok(None);
        };
        Some(index)
    } else {
        None
    };
    Ok(Some(Selection {
        partition,
        order,
        payload,
    }))
}

fn primitive(cell: Cell<'_>) -> SemanticValue {
    match cell {
        Cell::Null => SemanticValue::Null,
        Cell::Integer(value) => SemanticValue::from_value(&Value::Int64(value)),
        Cell::Float(value) => SemanticValue::from_value(&Value::Float64(value)),
        Cell::Boolean(value) => SemanticValue::Bool(value),
        Cell::Scalar(value) => SemanticValue::from_value(value),
        Cell::Text(_) => unreachable!("primitive bridge eligibility"),
    }
}

fn key_state_bytes(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    selection: &Selection,
    context: &WindowExecutionContext<'_>,
) -> Result<usize, cassie_runtime::CassieError> {
    let width = add(selection.partition.len(), selection.order.len())?;
    let mut bytes = add(
        64,
        add(
            mul(width, size_of::<usize>())?,
            mul(
                rows.len(),
                add(
                    size_of::<Keys>(),
                    add(
                        mul(
                            width,
                            size_of::<SemanticValue>() + size_of::<WindowSortPart>(),
                        )?,
                        2 * size_of::<usize>() + size_of::<Target>(),
                    )?,
                )?,
            )?,
        )?,
    )?;
    let mut type_scratch = 0_usize;
    for row in rows {
        for column in &selection.partition {
            bytes = add(
                bytes,
                accounting::conversion_bytes(&row.entries()[*column].1, None)?,
            )?;
        }
        for (item, column) in function.order_by.iter().zip(&selection.order) {
            type_scratch = type_scratch.max(accounting::type_scratch(
                row,
                &item.expr,
                context.user_functions,
            )?);
            bytes = add(
                bytes,
                accounting::conversion_bytes(
                    &row.entries()[*column].1,
                    row.data_types().get(*column),
                )?,
            )?;
        }
    }
    add(bytes, type_scratch)
}

fn keys(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    selection: &Selection,
    context: &WindowExecutionContext<'_>,
) -> Result<(Vec<Keys>, QueryMemoryReservation, bool), QueryError> {
    let memory = context
        .controls
        .reserve_query_memory(key_state_bytes(rows, function, selection, context)?)?;
    let columns = selection
        .partition
        .iter()
        .chain(&selection.order)
        .copied()
        .collect::<Vec<_>>();
    let batch = row_bridge::from_rows(context.controls, rows, &columns)?;
    let native = batch.is_some();
    let mut keys = Vec::with_capacity(rows.len());
    for (lane, row) in rows.iter().enumerate() {
        check_timeout(context.controls)?;
        let mut partition = Vec::with_capacity(selection.partition.len());
        for (column, index) in selection.partition.iter().enumerate() {
            partition.push(if let Some(batch) = &batch {
                primitive(batch.cell(column, lane)?)
            } else {
                crate::executor::semantic::typed_value(
                    &row.entries()[*index].1,
                    row.data_types().get(*index),
                    Some(context.controls),
                )?
            });
        }
        let mut parts = Vec::with_capacity(selection.order.len());
        for (column, (item, index)) in function.order_by.iter().zip(&selection.order).enumerate() {
            let value = if let Some(batch) = &batch {
                primitive(batch.cell(selection.partition.len() + column, lane)?)
            } else {
                crate::executor::array_order::key(
                    row,
                    &item.expr,
                    &row.entries()[*index].1,
                    context.user_functions,
                    Some(context.controls),
                )?
            };
            parts.push(WindowSortPart {
                value,
                direction: item.direction.clone(),
                nulls: item.nulls,
            });
        }
        keys.push(Keys {
            partition,
            order: parts,
        });
    }
    Ok((keys, memory, native))
}

/// Rows of one partition follow the window's order, and rows that are peers in
/// it follow the text of their values.
fn sorted_indices(
    rows: &[BatchRow],
    keys: &[Keys],
    function: &WindowFunctionCall,
    controls: &QueryExecutionControls,
) -> Result<Vec<usize>, QueryError> {
    crate::executor::sort::runs::sorted_positions(
        rows,
        controls,
        !function.order_by.is_empty(),
        |left, right| {
            keys[left]
                .partition
                .cmp(&keys[right].partition)
                .then_with(|| compare_window_sort_parts(&keys[left].order, &keys[right].order))
        },
    )
}

fn peers(left: &Keys, right: &Keys) -> bool {
    left.order.len() == right.order.len()
        && left
            .order
            .iter()
            .zip(&right.order)
            .all(|(left, right)| left.value == right.value)
}

fn targets(
    keys: &[Keys],
    indices: &[usize],
    function: &WindowFunctionCall,
    controls: &QueryExecutionControls,
) -> Result<Vec<Target>, QueryError> {
    let name = kind(function).expect("supported selection");
    let mut targets = vec![Target::Null; keys.len()];
    let mut start = 0;
    while start < indices.len() {
        let mut end = start + 1;
        while end < indices.len() && keys[indices[start]].partition == keys[indices[end]].partition
        {
            check_timeout(controls)?;
            end += 1;
        }
        let mut peer = start;
        let mut dense = 1;
        while peer < end {
            let mut peer_end = peer + 1;
            while peer_end < end && peers(&keys[indices[peer]], &keys[indices[peer_end]]) {
                check_timeout(controls)?;
                peer_end += 1;
            }
            for position in peer..peer_end {
                check_timeout(controls)?;
                let relative = position - start;
                targets[indices[position]] = match name {
                    "row_number" => Target::Rank(i64::try_from(relative + 1).unwrap_or(i64::MAX)),
                    "rank" => Target::Rank(i64::try_from(peer - start + 1).unwrap_or(i64::MAX)),
                    "dense_rank" => Target::Rank(dense),
                    "lag" => {
                        if relative == 0 {
                            Target::Null
                        } else {
                            Target::Row(indices[position - 1])
                        }
                    }
                    "lead" => {
                        if position + 1 == end {
                            Target::Null
                        } else {
                            Target::Row(indices[position + 1])
                        }
                    }
                    "first_value" | "last_value" => {
                        let bounds = function.frame.as_ref().map_or(
                            Some((
                                0,
                                if function.order_by.is_empty() {
                                    end - start - 1
                                } else {
                                    peer_end - start - 1
                                },
                            )),
                            |frame| frame_row_bounds(relative, end - start, frame),
                        );
                        bounds.map_or(Target::Null, |(first, last)| {
                            Target::Row(
                                indices[start + if name == "first_value" { first } else { last }],
                            )
                        })
                    }
                    _ => unreachable!("validated function"),
                };
            }
            peer = peer_end;
            dense += 1;
        }
        start = end;
    }
    Ok(targets)
}

fn payload(
    rows: &[BatchRow],
    column: usize,
    controls: &QueryExecutionControls,
) -> Result<TypedBatch, QueryError> {
    let bytes = rows
        .iter()
        .try_fold(mul(rows.len(), size_of::<Value>())?, |bytes, row| {
            add(bytes, value_clone_bytes(&row.entries()[column].1)?)
        })?;
    let _memory = controls.reserve_query_memory(bytes)?;
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        check_timeout(controls)?;
        values.push(row.entries()[column].1.clone());
    }
    // Existing ScalarBacked transport carries exact original variants; public type stays separate.
    TypedBatch::from_columns(
        controls,
        &[(String::new().into(), DataType::Json)],
        &[values],
        rows.len(),
        None,
    )
}

fn apply_one(
    rows: &mut [BatchRow],
    window_index: usize,
    function: &WindowFunctionCall,
    output_alias: &str,
    selection: &Selection,
    context: &WindowExecutionContext<'_>,
) -> Result<bool, QueryError> {
    let (keys, _state_memory, native) = keys(rows, function, selection, context)?;
    let indices = sorted_indices(rows, &keys, function, context.controls)?;
    let targets = targets(&keys, &indices, function, context.controls)?;
    let payload = selection
        .payload
        .map(|column| payload(rows, column, context.controls))
        .transpose()?;
    let data_type = match selection.payload {
        Some(column) => rows
            .first()
            .and_then(|row| row.data_types().get(column))
            .unwrap_or(&DataType::Null),
        None => &DataType::BigInt,
    };
    let name = crate::executor::projection::window_value_key(window_index);
    let output_bytes = output_bytes(
        rows,
        &targets,
        selection.payload,
        &name,
        output_alias,
        data_type,
    )?;
    let output_memory = Arc::new(context.controls.reserve_query_memory(output_bytes)?);
    let mut values = Vec::with_capacity(rows.len());
    for target in targets {
        check_timeout(context.controls)?;
        values.push(match target {
            Target::Null => Value::Null,
            Target::Rank(value) => Value::Int64(value),
            Target::Row(index) => payload
                .as_ref()
                .expect("value window payload")
                .cell(0, index)?
                .to_owned(),
        });
    }
    let types = rows.first().and_then(|row| {
        if row.data_types().is_empty()
            && !matches!(
                data_type,
                DataType::Array(_) | DataType::Jsonb | DataType::Char { .. }
            )
        {
            return None;
        }
        let mut types = Vec::with_capacity(row.entries().len() + 1);
        types.extend(row.data_types().iter().take(row.entries().len()).cloned());
        types.resize(row.entries().len(), DataType::Null);
        types.push(data_type.clone());
        Some(Arc::new(types))
    });
    let mut attacher = batch::LeaseAttacher::new(context.controls, output_memory);
    let mut column = batch::ColumnAppender::new(&name, output_alias);
    for (row, value) in rows.iter_mut().zip(values) {
        check_timeout(context.controls)?;
        attacher.attach(row)?;
        column.append(row, value)?;
        if let Some(types) = &types {
            row.set_data_types(Arc::clone(types));
        }
    }
    check_timeout(context.controls)?;
    Ok(native)
}

fn output_bytes(
    rows: &[BatchRow],
    targets: &[Target],
    payload: Option<usize>,
    name: &str,
    output_alias: &str,
    data_type: &DataType,
) -> Result<usize, cassie_runtime::CassieError> {
    let mut bytes = add(
        mul(rows.len(), size_of::<Value>())?,
        size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>(),
    )?;
    // A row that gains its slot by moving to a larger buffer holds both of them
    // until its values have moved.
    bytes = add(bytes, mul(rows.len(), size_of::<(ColumnName, Value)>())?)?;
    let largest = rows.iter().try_fold(0_usize, |largest, row| {
        Ok::<_, cassie_runtime::CassieError>(largest.max(row.append_slot_backing_bytes()?))
    })?;
    let aliases = rows.first().map_or(0, |row| row.aliases().len());
    bytes = add(bytes, add(largest, BatchRow::SHAPE_BYTES)?)?;
    bytes = add(
        bytes,
        mul(add(aliases, 1)?, size_of::<(ColumnName, usize)>())?,
    )?;
    bytes = add(
        bytes,
        add(
            ColumnName::text_bytes(name.len()),
            ColumnName::text_bytes(output_alias.len()),
        )?,
    )?;
    for target in targets {
        if let (Target::Row(index), Some(column)) = (target, payload) {
            bytes = add(bytes, value_clone_bytes(&rows[*index].entries()[column].1)?)?;
        }
    }
    if let Some(row) = rows.first() {
        if !row.data_types().is_empty()
            || matches!(
                data_type,
                DataType::Array(_) | DataType::Jsonb | DataType::Char { .. }
            )
        {
            bytes = add(
                bytes,
                add(
                    size_of::<Vec<DataType>>() + 2 * size_of::<usize>(),
                    mul(add(row.entries().len(), 1)?, size_of::<DataType>())?,
                )?,
            )?;
            for data_type in row
                .data_types()
                .iter()
                .take(row.entries().len())
                .chain(std::iter::once(data_type))
            {
                bytes = add(bytes, data_type_clone_bytes(data_type)?)?;
            }
        }
    }
    Ok(bytes)
}

fn chunk(rows: Vec<BatchRow>, controls: &QueryExecutionControls) -> Result<Vec<Batch>, QueryError> {
    let mut rows = rows.into_iter();
    let mut output = Vec::with_capacity(rows.len().div_ceil(batch::DEFAULT_BATCH_SIZE));
    while rows.len() > 0 {
        check_timeout(controls)?;
        let count = rows.len().min(batch::DEFAULT_BATCH_SIZE);
        let mut batch = Vec::with_capacity(count);
        batch.extend(rows.by_ref().take(count));
        output.push(batch);
    }
    Ok(output)
}

#[cfg(test)]
mod lease_tests;
