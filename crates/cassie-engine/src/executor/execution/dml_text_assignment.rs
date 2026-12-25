//! What a character column stores for a value of another type, and which text a
//! number column refuses.
//!
//! The binder casts an assigned expression where it knows its type. A selected
//! value and a parameter arrive here as they are.

use super::{CassieSession, DataType, QueryError, Value};
use crate::types::extended::temporal::{default_session, ops};
use crate::types::typed::TypedValue;

/// The text of `value` when it is assigned to a character column and is not
/// already stored as its text. A date or time is written in the session's
/// format and time zone.
pub(super) fn as_text(
    value: &Value,
    data_type: &DataType,
    session: Option<&CassieSession>,
) -> Result<Option<Value>, QueryError> {
    if !matches!(
        data_type.flattened(),
        DataType::Name | DataType::Text | DataType::Char { .. } | DataType::Varchar { .. }
    ) {
        return Ok(None);
    }
    let text = match value {
        Value::Bool(flag) if *data_type.flattened() == DataType::Name => {
            if *flag { "t" } else { "f" }.to_owned()
        }
        Value::Bool(flag) => flag.to_string(),
        Value::Int64(integer) => integer.to_string(),
        Value::Float64(float) => crate::types::float_text::format(*float),
        // The cast to `text` names the netmask, which the output form leaves out.
        Value::Typed(TypedValue::Inet(address)) => {
            crate::types::extended::network::format_network(*address, true)
        }
        Value::Typed(typed) if ops::is_temporal(typed) || !typed.to_json().is_string() => {
            let session = session.and_then(CassieSession::binding_temporal_session);
            typed.text_in(session.as_deref().unwrap_or_else(|| default_session()))
        }
        // The elements of an enum or composite array, or of a `timestamp` or
        // `time` array, say nothing about their type here. They stay as they are
        // and the column refuses them.
        Value::Array(array)
            if !array
                .elements()
                .iter()
                .any(|element| holds_stored_value(element) || holds_stored_time(element)) =>
        {
            let element_type = match array.elements().iter().find(|element| !element.is_null()) {
                Some(Value::Bool(_)) => DataType::Boolean,
                Some(Value::Json(_)) => DataType::Jsonb,
                _ => DataType::Text,
            };
            let session = session.and_then(CassieSession::binding_temporal_session);
            let session = session.as_deref().unwrap_or_else(|| default_session());
            match crate::types::array_value::format_text_in(array, &element_type, session) {
                Some(text) => text,
                None => return Ok(None),
            }
        }
        Value::Json(document) if !holds_stored_value(value) => {
            crate::types::jsonb::format(document).map_err(cassie_runtime::CassieError::TypeInput)?
        }
        Value::Null
        | Value::String(_)
        | Value::Vector(_)
        | Value::Typed(_)
        | Value::Array(_)
        | Value::Json(_) => return Ok(None),
    };
    Ok(Some(Value::String(text)))
}

/// Whether `value` is the stored document of an enum or composite value.
fn holds_stored_value(value: &Value) -> bool {
    let Value::Json(document) = value else {
        return false;
    };
    document
        .as_object()
        .is_some_and(|object| object.keys().any(|key| key.starts_with("$cassie_")))
}

/// Whether `value` is an array element that reads as a stored `timestamp` or
/// `time`, whose text is another one. It may also be a text that reads the same.
fn holds_stored_time(value: &Value) -> bool {
    use crate::types::temporal::{canonical_time, is_canonical_timestamp_text, time_text};
    let Value::String(text) = value else {
        return false;
    };
    is_canonical_timestamp_text(text)
        || (canonical_time(text).is_ok_and(|stored| stored == *text)
            && time_text(text).is_ok_and(|written| written != *text))
}

/// Refuses text for a whole or floating number column as `PostgreSQL` does. An
/// untyped literal has become a number before it arrives here.
pub(super) fn refuse_text(
    field: &str,
    value: &Value,
    data_type: &DataType,
) -> Result<(), QueryError> {
    if !matches!(value, Value::String(_)) {
        return Ok(());
    }
    let number = match data_type.flattened() {
        DataType::SmallInt => "smallint",
        DataType::Int => "integer",
        DataType::BigInt => "bigint",
        DataType::Float => "double precision",
        _ => return Ok(()),
    };
    let type_name = match data_type {
        DataType::Domain(_) => data_type.type_name(),
        _ => number.to_string(),
    };
    Err(
        cassie_runtime::CassieError::from(cassie_runtime::DiagnosticError::new(
            "42804",
            format!("column \"{field}\" is of type {type_name} but expression is of type text"),
        ))
        .into(),
    )
}
