//! Arrays of dates and times whose elements are converted to another type.
//!
//! An array keeps a `date`, a `time` and a `timestamp` as the text that a column
//! stores, which no longer says that it has no time zone. Only the declared type
//! of the array does.

use super::{QueryError, ScalarValue};
use crate::types::extended::ExtendedType;
use crate::types::{DataType, SqlArray, Value};

/// The declared type of the elements of an array, in any number of dimensions.
/// `None` for a type that is not an array.
pub(crate) fn element(data_type: &DataType) -> Option<&DataType> {
    let DataType::Array(inner) = data_type.flattened() else {
        return None;
    };
    Some(element(inner).unwrap_or(inner))
}

/// A date or time type without its precision. `None` for another type.
pub(crate) fn kind(data_type: &DataType) -> Option<ExtendedType> {
    Some(match data_type.flattened() {
        DataType::Date | DataType::Extended(ExtendedType::Date) => ExtendedType::Date,
        DataType::Time | DataType::Extended(ExtendedType::Time { .. }) => {
            ExtendedType::Time { precision: None }
        }
        DataType::Extended(ExtendedType::TimeTz { .. }) => ExtendedType::TimeTz { precision: None },
        DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }) => {
            ExtendedType::Timestamp { precision: None }
        }
        DataType::Extended(ExtendedType::TimestampTz { .. }) => {
            ExtendedType::TimestampTz { precision: None }
        }
        _ => return None,
    })
}

pub(crate) use crate::types::stored_text::stored_time_type as stored_kind;

/// An element that an array holds, as a value of the type `of`.
pub(crate) fn read(held: Value, of: ExtendedType) -> Value {
    let parsed = match &held {
        Value::String(text) => of.parse_text(text).ok(),
        _ => None,
    };
    parsed.map_or(held, Value::Typed)
}

/// Whether the elements of an array of `source` are converted to be elements of
/// an array of `target`.
pub(crate) fn converts(source: &DataType, target: &DataType) -> bool {
    let source = element(source).and_then(kind);
    let target = element(target).and_then(kind);
    source
        .zip(target)
        .is_some_and(|(source, target)| source != target)
}

/// The type that `PostgreSQL` resolves `left` and `right` to when both are dates
/// or both are times of day: the one with a time zone, and a timestamp before a
/// date.
pub(crate) fn common(left: ExtendedType, right: ExtendedType) -> Option<ExtendedType> {
    let rank = |kind| match kind {
        ExtendedType::Date => Some((false, 0)),
        ExtendedType::Timestamp { .. } => Some((false, 1)),
        ExtendedType::TimestampTz { .. } => Some((false, 2)),
        ExtendedType::Time { .. } => Some((true, 0)),
        ExtendedType::TimeTz { .. } => Some((true, 1)),
        _ => None,
    };
    let (left_is_time, left_rank) = rank(left)?;
    let (right_is_time, right_rank) = rank(right)?;
    (left_is_time == right_is_time).then_some(if left_rank < right_rank { right } else { left })
}

/// The [`common`] type of two declared types that differ.
pub(crate) fn common_type(left: &DataType, right: &DataType) -> Option<DataType> {
    let (left, right) = (kind(left)?, kind(right)?);
    if left == right {
        return None;
    }
    common(left, right).map(declared)
}

/// How a column of the type `kind` is declared.
pub(crate) fn declared(kind: ExtendedType) -> DataType {
    match kind {
        ExtendedType::Date => DataType::Date,
        ExtendedType::Time { precision: None } => DataType::Time,
        ExtendedType::Timestamp { precision: None } => DataType::Timestamp,
        kind => DataType::Extended(kind),
    }
}

/// Converts each element of an array that `source` declares to hold another date
/// or time type than `target`, as a single value of its type is converted.
/// `None` for another value or type.
pub(crate) fn cast(
    value: &ScalarValue,
    target: &DataType,
    source: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Option<Result<ScalarValue, QueryError>> {
    let ScalarValue::Array(array) = value else {
        return None;
    };
    let source = source.filter(|source| converts(source, target))?;
    let source_kind = element(source).and_then(kind)?;
    let element_type = element(target)?;
    let converted = array
        .elements()
        .iter()
        .map(|value| {
            if value.is_null() {
                return Ok(Value::Null);
            }
            super::super::cast_value_in(&read(value.clone(), source_kind), element_type, controls)
        })
        .collect::<Result<Vec<_>, _>>()
        .and_then(|elements| {
            SqlArray::new(array.dimensions().to_vec(), elements)
                .map_err(|message| cassie_runtime::CassieError::ArrayInput(message).into())
        });
    Some(converted.map(ScalarValue::Array))
}
