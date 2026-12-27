//! Scalar RANGE bounds over the partition's native order keys.

#[cfg(test)]
#[path = "range_tests.rs"]
mod tests;

#[path = "range_offsets.rs"]
mod offsets;

use std::borrow::Cow;
use std::mem::size_of;

use num_bigint::BigInt;
use num_traits::ToPrimitive;

use crate::sql::ast::Expr;
use crate::types::extended::numeric::Numeric;
use crate::types::typed::TypedValue;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};

use super::{
    evaluate_owned_window_expr, filter, peer_groups, AdmittedWindowBuffer, BatchRow, CmpOrdering,
    QueryError, SortDirection, Value, WindowExecutionContext, WindowFrame, WindowFrameBound,
    WindowFunctionCall,
};

pub(super) fn frame_range_bounds(
    position: usize,
    indices: &[usize],
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    frame: &WindowFrame,
    context: &WindowExecutionContext<'_>,
) -> Result<Option<(usize, usize)>, QueryError> {
    let groups = peer_groups(indices, rows, function, context)?;
    if !matches!(
        frame.start,
        WindowFrameBound::Preceding(_) | WindowFrameBound::Following(_)
    ) && !matches!(
        frame.end,
        WindowFrameBound::Preceding(_) | WindowFrameBound::Following(_)
    ) {
        return peer_range_bounds(position, indices.len(), &groups, frame);
    }
    if function.order_by.len() != 1 {
        return Err(QueryError::General(
            "RANGE offset frames require exactly one ordering expression".to_string(),
        ));
    }
    let order = &function.order_by[0];
    let keys = evaluate_order_keys(indices, rows, &order.expr, context)?;
    let values = &keys.values;
    if matches!(values[position], Value::Null) {
        let null_frame = WindowFrame {
            unit: frame.unit,
            start: range_null_bound(frame.start),
            end: range_null_bound(frame.end),
            exclusion: frame.exclusion,
            offsets: None,
        };
        return peer_range_bounds(position, indices.len(), &groups, &null_frame);
    }
    let range = RangeOffsetContext {
        frame,
        direction: &order.direction,
        controls: context.controls,
    };
    if frame.offsets.is_some() || values.iter().any(offsets::is_temporal) {
        return offsets::bounds(position, &groups, &range, values);
    }
    if values
        .iter()
        .all(|value| matches!(value, Value::Null | Value::Int64(_)))
    {
        let mut integer_values = AdmittedWindowBuffer::new(values.len(), context.controls)?;
        for value in values {
            context.controls.check_interruption()?;
            integer_values.values.push(value.as_i64().map(i128::from));
        }
        return range_offset_bounds(
            position,
            &groups,
            &range,
            &integer_values.values,
            |value, offset| value + offset,
            i128::cmp,
        );
    }
    if values
        .iter()
        .any(|value| matches!(value, Value::Typed(TypedValue::Numeric(_))))
    {
        return decimal_range_bounds(position, &groups, &range, values);
    }
    let mut float_values = AdmittedWindowBuffer::new(values.len(), context.controls)?;
    for value in values {
        context.controls.check_interruption()?;
        float_values.values.push(match value {
            Value::Null => None,
            Value::Typed(TypedValue::Real(value)) => Some(f64::from(*value)),
            _ => Some(value.as_f64().ok_or_else(non_numeric_order_key)?),
        });
    }
    range_offset_bounds(
        position,
        &groups,
        &range,
        &float_values.values,
        |value, offset| value + offset.to_f64().expect("integer RANGE offset fits FLOAT8"),
        |value, target| {
            crate::types::semantic::compare_values(
                &Value::Float64(*value),
                &Value::Float64(*target),
            )
        },
    )
}

fn evaluate_order_keys(
    indices: &[usize],
    rows: &[BatchRow],
    expression: &Expr,
    context: &WindowExecutionContext<'_>,
) -> Result<AdmittedWindowBuffer<Value>, QueryError> {
    let mut keys = AdmittedWindowBuffer::new(indices.len(), context.controls)?;
    for &index in indices {
        let memory = filter::EvaluationMemory::new(context.controls)?;
        let value = evaluate_owned_window_expr(&rows[index], expression, &memory, context)?;
        context.controls.check_interruption()?;
        let retained = value_clone_bytes(&value)?;
        if retained > memory.bytes() {
            memory.grow(retained - memory.bytes())?;
        }
        memory.shrink_to(retained);
        keys.memory.absorb(memory.into_reservation());
        keys.values.push(value);
    }
    Ok(keys)
}

fn decimal_range_bounds(
    position: usize,
    groups: &[(usize, usize)],
    range: &RangeOffsetContext<'_>,
    values: &[Value],
) -> Result<Option<(usize, usize)>, QueryError> {
    let _workspace = range
        .controls
        .reserve_query_memory(decimal_workspace(values)?)?;
    let mut decimals = AdmittedWindowBuffer::new(values.len(), range.controls)?;
    for value in values {
        range.controls.check_interruption()?;
        decimals.values.push(match value {
            Value::Null => None,
            Value::Int64(value) => Some(Cow::Owned(Numeric::from_i64(*value))),
            Value::Typed(TypedValue::Numeric(value)) => Some(Cow::Borrowed(value)),
            _ => return Err(non_numeric_order_key()),
        });
    }
    range_offset_bounds(
        position,
        groups,
        range,
        &decimals.values,
        |value, offset| decimal_boundary(value, offset),
        |value, target| value.compare(target),
    )
}

fn non_numeric_order_key() -> QueryError {
    QueryError::General("RANGE offset ordering expression must be numeric".into())
}

fn decimal_workspace(values: &[Value]) -> Result<usize, QueryError> {
    let mut max_bytes = size_of::<i64>();
    let mut max_scale = 0;
    for value in values {
        if let Value::Typed(typed @ TypedValue::Numeric(Numeric::Finite { scale, .. })) = value {
            max_bytes = max_bytes.max(typed.heap_bytes());
            max_scale = max_scale.max(*scale);
        }
    }
    // Decimal alignment can add just under four bits per scale digit. The
    // scratch covers the target, power-of-ten products and comparison copies.
    let alignment_bytes = usize::try_from(max_scale.div_ceil(2)).unwrap_or(usize::MAX);
    let coefficient = add(add(max_bytes, alignment_bytes)?, size_of::<i128>())?;
    let widened_integers = values
        .iter()
        .filter(|value| matches!(value, Value::Int64(_)))
        .count();
    Ok(add(
        mul(widened_integers, size_of::<i64>())?,
        mul(coefficient, 12)?,
    )?)
}

fn decimal_boundary(value: &Numeric, offset: i128) -> Numeric {
    let Numeric::Finite { mantissa, scale } = value else {
        return value.clone();
    };
    // An internal frame boundary may exceed the range of a storable NUMERIC.
    let offset = Numeric::rescaled_mantissa(&BigInt::from(offset), 0, *scale);
    Numeric::finite(mantissa + offset, *scale)
}

struct RangeOffsetContext<'a> {
    frame: &'a WindowFrame,
    direction: &'a SortDirection,
    controls: &'a QueryExecutionControls,
}

fn range_offset_bounds<T, B>(
    position: usize,
    groups: &[(usize, usize)],
    range: &RangeOffsetContext<'_>,
    values: &[Option<T>],
    make_target: impl Fn(&T, i128) -> B,
    compare: impl Fn(&T, &B) -> CmpOrdering,
) -> Result<Option<(usize, usize)>, QueryError> {
    let current = values[position]
        .as_ref()
        .ok_or_else(|| QueryError::General("window RANGE value is missing".into()))?;
    let ascending = matches!(range.direction, SortDirection::Asc);
    let target = |bound: WindowFrameBound| {
        let offset = match bound {
            WindowFrameBound::Preceding(offset) => -i128::from(offset),
            WindowFrameBound::Following(offset) => i128::from(offset),
            _ => 0,
        };
        make_target(current, if ascending { offset } else { -offset })
    };
    range_target_bounds(
        position,
        groups,
        range,
        values,
        (&target(range.frame.start), &target(range.frame.end)),
        compare,
    )
}

/// The frame between two values that are already computed. A bound without an
/// offset doesn't read its value.
fn range_target_bounds<T, B>(
    position: usize,
    groups: &[(usize, usize)],
    range: &RangeOffsetContext<'_>,
    values: &[Option<T>],
    (start_target, end_target): (&B, &B),
    compare: impl Fn(&T, &B) -> CmpOrdering,
) -> Result<Option<(usize, usize)>, QueryError> {
    range.controls.check_interruption()?;
    let ascending = matches!(range.direction, SortDirection::Asc);
    let ordered = |value: &T, target: &B| {
        let order = compare(value, target);
        if ascending {
            order
        } else {
            order.reverse()
        }
    };
    let partition_len = values.len();
    let start = match range.frame.start {
        WindowFrameBound::UnboundedPreceding => 0,
        WindowFrameBound::CurrentRow => groups
            .iter()
            .find(|(start, end)| (*start..=*end).contains(&position))
            .map_or(position, |group| group.0),
        _ => range_start_boundary(values, start_target, &ordered, range.controls)?,
    };
    let end = match range.frame.end {
        WindowFrameBound::UnboundedFollowing => partition_len.saturating_sub(1),
        WindowFrameBound::CurrentRow => groups
            .iter()
            .find(|(start, end)| (*start..=*end).contains(&position))
            .map_or(position, |group| group.1),
        _ => {
            let Some(end) = range_end_boundary(values, end_target, &ordered, range.controls)?
            else {
                // No row satisfies the end bound, so the frame ends before the first row.
                return Ok(None);
            };
            end
        }
    };
    range.controls.check_interruption()?;
    Ok((start <= end && start < partition_len)
        .then_some((start, end.min(partition_len.saturating_sub(1)))))
}

const fn range_null_bound(bound: WindowFrameBound) -> WindowFrameBound {
    match bound {
        WindowFrameBound::Preceding(_) | WindowFrameBound::Following(_) => {
            WindowFrameBound::CurrentRow
        }
        other => other,
    }
}

fn peer_range_bounds(
    position: usize,
    partition_len: usize,
    groups: &[(usize, usize)],
    frame: &WindowFrame,
) -> Result<Option<(usize, usize)>, QueryError> {
    let current = groups
        .iter()
        .position(|(start, end)| (*start..=*end).contains(&position))
        .ok_or_else(|| QueryError::General("window peer group is missing".to_string()))?;
    let start = match frame.start {
        WindowFrameBound::UnboundedPreceding => 0,
        WindowFrameBound::CurrentRow => groups[current].0,
        WindowFrameBound::UnboundedFollowing => partition_len,
        _ => unreachable!(),
    };
    let end = match frame.end {
        WindowFrameBound::UnboundedFollowing => partition_len.saturating_sub(1),
        WindowFrameBound::CurrentRow => groups[current].1,
        WindowFrameBound::UnboundedPreceding => 0,
        _ => unreachable!(),
    };
    Ok((start <= end && start < partition_len).then_some((start, end)))
}

fn range_start_boundary<T, B>(
    values: &[Option<T>],
    target: &B,
    compare: &impl Fn(&T, &B) -> CmpOrdering,
    controls: &QueryExecutionControls,
) -> Result<usize, QueryError> {
    let mut after_last_value = 0;
    for (position, value) in values.iter().enumerate() {
        controls.check_interruption()?;
        if let Some(value) = value {
            let order = compare(value, target);
            controls.check_interruption()?;
            if order.is_ge() {
                return Ok(position);
            }
            after_last_value = position + 1;
        }
    }
    // Only trailing NULL rows can follow a bound beyond the last value.
    Ok(after_last_value)
}

fn range_end_boundary<T, B>(
    values: &[Option<T>],
    target: &B,
    compare: &impl Fn(&T, &B) -> CmpOrdering,
    controls: &QueryExecutionControls,
) -> Result<Option<usize>, QueryError> {
    let mut before_first_value = values.len().checked_sub(1);
    for (position, value) in values.iter().enumerate().rev() {
        controls.check_interruption()?;
        if let Some(value) = value {
            let order = compare(value, target);
            controls.check_interruption()?;
            if order.is_le() {
                return Ok(Some(position));
            }
            before_first_value = position.checked_sub(1);
        }
    }
    // A bound preceding the first value can still include leading NULL rows.
    Ok(before_first_value)
}
