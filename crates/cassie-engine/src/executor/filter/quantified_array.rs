//! `left op ANY|SOME|ALL (array)` over the JSON or text array carrier.
//!
//! A NULL array yields NULL. Otherwise ANY is true when one element compares
//! true and ALL is false when one compares false; an undecided NULL
//! comparison leaves the result unknown, and the empty array yields false for
//! ANY and true for ALL.
use super::{BinaryOp, PredicateResult, QueryError, ScalarValue};
use crate::types::extended::temporal::ops;
use crate::types::extended::ExtendedType;
use cassie_runtime::controls::QueryExecutionControls;

pub(super) fn evaluate(
    left: &ScalarValue,
    comparison: &BinaryOp,
    all: bool,
    right: &ScalarValue,
    controls: Option<&QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    let Some(elements) = elements(right)? else {
        return Ok(ScalarValue::Null);
    };
    let mut result = if all {
        PredicateResult::True
    } else {
        PredicateResult::False
    };
    for element in &elements {
        if let Some(controls) = controls {
            controls.check_interruption()?;
        }
        let element = coerced(left, element);
        match (
            all,
            super::binary::binary_scalar_with_controls(left, comparison, &element, controls)?
                .predicate_result()?,
        ) {
            (false, PredicateResult::True) => return Ok(ScalarValue::Bool(true)),
            (true, PredicateResult::False) => return Ok(ScalarValue::Bool(false)),
            (_, PredicateResult::Unknown) => result = PredicateResult::Unknown,
            _ => {}
        }
    }
    Ok(result.into_scalar())
}

fn elements(array: &ScalarValue) -> Result<Option<Vec<ScalarValue>>, QueryError> {
    let json = match array {
        ScalarValue::Null => return Ok(None),
        ScalarValue::Array(array) => {
            return Ok(Some(
                array
                    .elements()
                    .iter()
                    .map(super::scalar_from_value)
                    .collect(),
            ))
        }
        ScalarValue::Json(text) | ScalarValue::Str(text) if text.trim_start().starts_with('[') => {
            crate::types::array::parse_json_document(text).map_err(|error| {
                cassie_runtime::CassieError::ArrayInput(format!("malformed array literal: {error}"))
            })?
        }
        ScalarValue::Str(text) => {
            crate::types::array::parse_text_array(text, &crate::types::DataType::Text)
                .map_err(|error| cassie_runtime::CassieError::ArrayInput(error.to_string()))?
        }
        _ => {
            return Err(cassie_runtime::CassieError::Execution(
                "op ANY/ALL (array) requires array on right side".into(),
            )
            .into())
        }
    };
    let serde_json::Value::Array(values) = json else {
        return Err(cassie_runtime::CassieError::Execution(
            "op ANY/ALL (array) requires array on right side".into(),
        )
        .into());
    };
    Ok(Some(values.iter().map(element).collect()))
}

/// An element of an untyped text array literal takes the left operand's
/// boolean or numeric type, as the unknown literal is resolved against it. A
/// stored timestamp beside a date or time is a timestamp again, and a number or
/// boolean of a `jsonb` array beside a column that holds one is that value.
fn coerced(left: &ScalarValue, element: &ScalarValue) -> ScalarValue {
    if let ScalarValue::Json(document) = element {
        return held_value(left, document).unwrap_or_else(|| element.clone());
    }
    let ScalarValue::Str(text) = element else {
        return element.clone();
    };
    match left {
        ScalarValue::Bool(_) => crate::types::boolean::parse_text(text)
            .map_or_else(|| element.clone(), ScalarValue::Bool),
        ScalarValue::Int(_) => text
            .trim()
            .parse::<i64>()
            .map_or_else(|_| element.clone(), ScalarValue::Int),
        ScalarValue::Float(_) => text
            .trim()
            .parse::<f64>()
            .map_or_else(|_| element.clone(), ScalarValue::Float),
        ScalarValue::Typed(typed) if ops::is_temporal(typed) => {
            stored_timestamp(text).unwrap_or_else(|| element.clone())
        }
        _ => element.clone(),
    }
}

/// The number or boolean of a JSON `document` when `left` is one as well.
fn held_value(left: &ScalarValue, document: &str) -> Option<ScalarValue> {
    let is_same_kind = match left {
        ScalarValue::Bool(_) => serde_json::Value::is_boolean,
        ScalarValue::Int(_) | ScalarValue::Float(_) => serde_json::Value::is_number,
        _ => return None,
    };
    serde_json::from_str::<serde_json::Value>(document)
        .ok()
        .filter(is_same_kind)
        .map(|value| element(&value))
}

/// An array holds a timestamp without a zone as the text that a column stores,
/// which ends in `Z`. A `timestamptz` beside it reads the timestamp in the
/// session's time zone, not as that text in UTC.
fn stored_timestamp(text: &str) -> Option<ScalarValue> {
    if crate::types::temporal::canonical_timestamp(text).ok()? != text {
        return None;
    }
    let kind = ExtendedType::Timestamp { precision: None };
    kind.parse_text(text).ok().map(ScalarValue::Typed)
}

fn element(value: &serde_json::Value) -> ScalarValue {
    match value {
        serde_json::Value::Null => ScalarValue::Null,
        serde_json::Value::Bool(value) => ScalarValue::Bool(*value),
        serde_json::Value::Number(number) => number.as_i64().map_or_else(
            || {
                number
                    .as_f64()
                    .map_or(ScalarValue::Null, ScalarValue::Float)
            },
            ScalarValue::Int,
        ),
        serde_json::Value::String(text) => ScalarValue::Str(text.clone()),
        other => ScalarValue::Json(other.to_string()),
    }
}
