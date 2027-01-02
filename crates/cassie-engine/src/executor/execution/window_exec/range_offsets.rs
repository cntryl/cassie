//! `RANGE` offsets that are not whole numbers, and offsets from temporal keys.
use std::cmp::Ordering;

use super::{range_target_bounds, AdmittedWindowBuffer, QueryError, RangeOffsetContext, Value};
use crate::sql::ast::{RangeOffset, SortDirection, WindowFrameBound};
use crate::types::extended::numeric::{self, Numeric};
use crate::types::extended::temporal::interval::Interval;
use crate::types::extended::temporal::ops::{self, ArithmeticOp, Operand, Outcome};
use crate::types::extended::temporal::{parse_interval, TemporalSession};
use crate::types::extended::TypeInputError;
use crate::types::typed::TypedValue;
use cassie_core::types::extended::numeric::math as numeric_math;
use cassie_runtime::CassieError;

pub(super) fn is_temporal(value: &Value) -> bool {
    matches!(value, Value::Typed(value) if ops::is_temporal(value))
}

/// The rows of the frame around `position`, whose key is not NULL.
pub(super) fn bounds(
    position: usize,
    groups: &[(usize, usize)],
    range: &RangeOffsetContext<'_>,
    values: &[Value],
) -> Result<Option<(usize, usize)>, QueryError> {
    let session = crate::executor::filter::temporal::session_of(Some(range.controls));
    let current = &values[position];
    let offsets = range.frame.offsets.as_deref();
    let ascending = matches!(range.direction, SortDirection::Asc);
    let target = |bound, offset: Option<&RangeOffset>, is_start: bool| {
        // An infinite offset from an infinite key reaches every row.
        let every = if is_start == ascending {
            f64::NEG_INFINITY
        } else {
            f64::NAN
        };
        boundary(current, bound, offset, (ascending, every), &session)
    };
    let start = target(
        range.frame.start,
        offsets.and_then(|offsets| offsets.start.as_ref()),
        true,
    )?;
    let end = target(
        range.frame.end,
        offsets.and_then(|offsets| offsets.end.as_ref()),
        false,
    )?;
    let mut keys = AdmittedWindowBuffer::new(values.len(), range.controls)?;
    for value in values {
        range.controls.check_interruption()?;
        keys.values
            .push((!matches!(value, Value::Null)).then_some(value));
    }
    range_target_bounds(
        position,
        groups,
        range,
        &keys.values,
        (&start, &end),
        |value, target| compare(value, target, &session),
    )
}

fn compare(value: &Value, target: &Value, session: &TemporalSession) -> Ordering {
    match (value, target) {
        (Value::Typed(left), Value::Typed(right)) if ops::is_temporal(left) => {
            ops::compare(left, right, session).unwrap_or(Ordering::Equal)
        }
        _ => crate::types::semantic::compare_values(value, target),
    }
}

/// `current` moved by the offset of `bound`, against the direction of the sort
/// for `PRECEDING`. `every` is the value that all rows are within.
fn boundary(
    current: &Value,
    bound: WindowFrameBound,
    offset: Option<&RangeOffset>,
    (ascending, every): (bool, f64),
    session: &TemporalSession,
) -> Result<Value, QueryError> {
    let (preceding, whole) = match bound {
        WindowFrameBound::Preceding(offset) => (true, offset),
        WindowFrameBound::Following(offset) => (false, offset),
        _ => return Ok(current.clone()),
    };
    let whole = RangeOffset::Number(whole.to_string());
    let offset = offset.unwrap_or(&whole);
    let subtract = preceding == ascending;
    match (current, offset) {
        (Value::Typed(key), RangeOffset::Interval(text)) if ops::is_temporal(key) => {
            // The parser has read the offset with these settings and refused a
            // negative one. Only the time zone of the session moves the key.
            let span = parse_interval(text, -1, &TemporalSession::default()).map_err(type_error)?;
            if let TypedValue::Time(time) = key {
                // The time of day does not wrap, and only the time of the span counts.
                let moved = if subtract {
                    time.checked_sub(span.micros)
                } else {
                    time.checked_add(span.micros)
                };
                return Ok(Value::Typed(TypedValue::Interval(Interval {
                    months: 0,
                    days: 0,
                    micros: moved.ok_or_else(unsupported)?,
                })));
            }
            if matches!(key, TypedValue::TimeTz(_)) {
                return Err(unsupported());
            }
            let op = if subtract {
                ArithmeticOp::Sub
            } else {
                ArithmeticOp::Add
            };
            match ops::arithmetic(
                &Operand::Typed(key.clone()),
                op,
                &Operand::Typed(TypedValue::Interval(span)),
                session,
            ) {
                Some(Ok(Outcome::Typed(value))) => Ok(Value::Typed(value)),
                Some(Err(error)) => Err(type_error(error)),
                _ => Err(unsupported()),
            }
        }
        (Value::Typed(TypedValue::Numeric(key)), RangeOffset::Number(text)) => {
            let offset = numeric::parse_text(text).map_err(type_error)?;
            moved(key, &offset, subtract).map(|value| match value {
                Value::Typed(TypedValue::Numeric(Numeric::NaN))
                    if !matches!(key, Numeric::NaN) && every.is_infinite() =>
                {
                    Value::Typed(TypedValue::Numeric(Numeric::NegInfinity))
                }
                value => value,
            })
        }
        (Value::Int64(key), RangeOffset::Number(text)) if text.parse::<u64>().is_ok() => {
            let offset = numeric::parse_text(text).map_err(type_error)?;
            moved(&Numeric::from_i64(*key), &offset, subtract)
        }
        (Value::Float64(_) | Value::Typed(TypedValue::Real(_)), RangeOffset::Number(text)) => {
            let key = current.as_f64().ok_or_else(unsupported)?;
            let offset = text.trim().parse::<f64>().map_err(|_| unsupported())?;
            let moved = if subtract { key - offset } else { key + offset };
            Ok(Value::Float64(if moved.is_nan() && !key.is_nan() {
                every
            } else {
                moved
            }))
        }
        _ => Err(unsupported()),
    }
}

fn moved(key: &Numeric, offset: &Numeric, subtract: bool) -> Result<Value, QueryError> {
    let value = if subtract {
        numeric_math::subtract(key, offset)
    } else {
        numeric_math::add(key, offset)
    };
    value
        .map(|value| Value::Typed(TypedValue::Numeric(value)))
        .map_err(type_error)
}

fn type_error(error: TypeInputError) -> QueryError {
    CassieError::TypeInput(error).into()
}

fn unsupported() -> QueryError {
    CassieError::Unsupported(
        "RANGE with offset PRECEDING/FOLLOWING is not supported for these key and offset types"
            .into(),
    )
    .into()
}
