//! Scalar RANGE bounds over the partition's native order keys.

#[cfg(test)]
#[path = "range_tests.rs"]
mod tests;

use std::borrow::Cow;
use std::mem::size_of;

use num_bigint::BigInt;
use num_traits::ToPrimitive;

use crate::executor::retained_memory::{add, mul};
use crate::types::extended::numeric::Numeric;
use crate::types::typed::TypedValue;

use super::{
    filter, peer_groups, BatchRow, CmpOrdering, QueryError, SortDirection, Value,
    WindowExecutionContext, WindowFrame, WindowFrameBound, WindowFunctionCall,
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
    let values = indices
        .iter()
        .map(|index| {
            filter::evaluate_expr_value(
                &rows[*index],
                &order.expr,
                context.params,
                context.search_context,
                context.user_functions,
                context.session,
                None,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    if matches!(values[position], Value::Null) {
        let null_frame = WindowFrame {
            unit: frame.unit,
            start: range_null_bound(frame.start),
            end: range_null_bound(frame.end),
            exclusion: frame.exclusion,
        };
        return peer_range_bounds(position, indices.len(), &groups, &null_frame);
    }
    if values
        .iter()
        .all(|value| matches!(value, Value::Null | Value::Int64(_)))
    {
        let integer_values = values
            .iter()
            .map(|value| value.as_i64().map(i128::from))
            .collect::<Vec<_>>();
        return range_offset_bounds(
            position,
            &groups,
            frame,
            &order.direction,
            &integer_values,
            |value, offset| value + offset,
            i128::cmp,
        );
    }
    if values
        .iter()
        .any(|value| matches!(value, Value::Typed(TypedValue::Numeric(_))))
    {
        let memory = context
            .controls
            .reserve_query_memory(decimal_workspace(&values)?)?;
        let (reserved_keys, _directory_memory) =
            crate::runtime::owned_memory::try_reserve_vec(values.len(), &memory)?;
        let mut decimals = reserved_keys;
        for value in &values {
            context.controls.check_interruption()?;
            decimals.push(match value {
                Value::Null => None,
                Value::Int64(value) => Some(Cow::Owned(Numeric::from_i64(*value))),
                Value::Typed(TypedValue::Numeric(value)) => Some(Cow::Borrowed(value)),
                _ => return Err(non_numeric_order_key()),
            });
        }
        return range_offset_bounds(
            position,
            &groups,
            frame,
            &order.direction,
            &decimals,
            |value, offset| decimal_boundary(value, offset),
            |value, target| value.compare(target),
        );
    }
    let float_values = values
        .iter()
        .map(|value| match value {
            Value::Null => Ok(None),
            Value::Typed(TypedValue::Real(value)) => Ok(Some(f64::from(*value))),
            _ => value.as_f64().map(Some).ok_or_else(non_numeric_order_key),
        })
        .collect::<Result<Vec<_>, _>>()?;
    range_offset_bounds(
        position,
        &groups,
        frame,
        &order.direction,
        &float_values,
        |value, offset| value + offset.to_f64().expect("integer RANGE offset fits FLOAT8"),
        |value, target| {
            crate::types::semantic::compare_values(
                &Value::Float64(*value),
                &Value::Float64(*target),
            )
        },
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

fn range_offset_bounds<T, B>(
    position: usize,
    groups: &[(usize, usize)],
    frame: &WindowFrame,
    direction: &SortDirection,
    values: &[Option<T>],
    make_target: impl Fn(&T, i128) -> B,
    compare: impl Fn(&T, &B) -> CmpOrdering,
) -> Result<Option<(usize, usize)>, QueryError> {
    let current = values[position]
        .as_ref()
        .ok_or_else(|| QueryError::General("window RANGE value is missing".into()))?;
    let ascending = matches!(direction, SortDirection::Asc);
    let target = |bound: WindowFrameBound| {
        let offset = match bound {
            WindowFrameBound::Preceding(offset) => -i128::from(offset),
            WindowFrameBound::Following(offset) => i128::from(offset),
            _ => 0,
        };
        make_target(current, if ascending { offset } else { -offset })
    };
    let ordered = |value: &T, target: &B| {
        let order = compare(value, target);
        if ascending {
            order
        } else {
            order.reverse()
        }
    };
    let partition_len = values.len();
    let start = match frame.start {
        WindowFrameBound::UnboundedPreceding => 0,
        WindowFrameBound::CurrentRow => groups
            .iter()
            .find(|(start, end)| (*start..=*end).contains(&position))
            .map_or(position, |group| group.0),
        bound => range_start_boundary(values, &target(bound), &ordered),
    };
    let end = match frame.end {
        WindowFrameBound::UnboundedFollowing => partition_len.saturating_sub(1),
        WindowFrameBound::CurrentRow => groups
            .iter()
            .find(|(start, end)| (*start..=*end).contains(&position))
            .map_or(position, |group| group.1),
        bound => {
            let Some(end) = range_end_boundary(values, &target(bound), &ordered) else {
                // No row satisfies the end bound, so the frame ends before the first row.
                return Ok(None);
            };
            end
        }
    };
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
) -> usize {
    values
        .iter()
        .position(|value| {
            value
                .as_ref()
                .is_some_and(|value| compare(value, target).is_ge())
        })
        // No ordered value reaches the bound: only trailing NULL rows, which an
        // unbounded end still covers, can follow it.
        .unwrap_or_else(|| {
            let trailing_nulls = values
                .iter()
                .rev()
                .take_while(|value| value.is_none())
                .count();
            values.len() - trailing_nulls
        })
}

/// Last row within the end bound, or `None` when no row lies within it. Leading
/// NULL rows precede every bound, so an unbounded start still covers them.
fn range_end_boundary<T, B>(
    values: &[Option<T>],
    target: &B,
    compare: &impl Fn(&T, &B) -> CmpOrdering,
) -> Option<usize> {
    values
        .iter()
        .rposition(|value| {
            value
                .as_ref()
                .is_some_and(|value| compare(value, target).is_le())
        })
        .or_else(|| {
            let leading_nulls = values.iter().take_while(|value| value.is_none()).count();
            leading_nulls.checked_sub(1)
        })
}
