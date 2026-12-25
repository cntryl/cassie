use super::super::extended::ExtendedType;
use super::super::stored_text::stored_element;
use super::super::{DataType, SqlArray, Value};
use super::{scalar_from_json, value_to_json};
use serde_json::Value as JsonValue;

impl SqlArray {
    /// Decode a storage envelope and recover each element's declared SQL type.
    ///
    /// Older arrays stored temporal and character values as strings. This
    /// retypes those carriers at the schema boundary without changing the
    /// persisted envelope. Dates and times without a zone are text again, as in
    /// an array that a query builds, so that the two compare alike.
    ///
    /// # Errors
    /// Returns an error for an invalid envelope or an element incompatible with
    /// `element_type`.
    pub fn from_storage_json_typed(
        value: &JsonValue,
        element_type: &DataType,
    ) -> Result<Self, String> {
        let mut array = Self::from_storage_json(value)?;
        for element in array.elements_mut() {
            if !matches!(element, Value::Null) {
                *element = stored_element(storage_element(element.clone(), element_type)?);
            }
        }
        Ok(array)
    }
}

fn storage_element(value: Value, data_type: &DataType) -> Result<Value, String> {
    if matches!(value, Value::Typed(_) | Value::Array(_) | Value::Vector(_)) {
        return Ok(value);
    }
    if !matches!(value, Value::String(_)) {
        return scalar_from_json(&value_to_json(&value), data_type)
            .or_else(|_| storage_element_scalar(value, data_type));
    }
    storage_element_scalar(value, data_type)
}

fn storage_element_scalar(value: Value, data_type: &DataType) -> Result<Value, String> {
    let kind = data_type.flattened();
    let Value::String(text) = value else {
        return scalar_from_json(&value_to_json(&value), kind);
    };
    let converted = match kind {
        DataType::Boolean => super::super::boolean::parse_text(&text)
            .map(Value::Bool)
            .ok_or_else(|| format!("invalid boolean array element {text:?}")),
        DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::ObjectId(_) => text
            .trim()
            .parse::<i64>()
            .map(Value::Int64)
            .map_err(|_| format!("invalid integer array element {text:?}")),
        DataType::Float => super::super::float_input::parse(&text)
            .map(Value::Float64)
            .map_err(|error| error.to_string()),
        DataType::Extended(kind @ (ExtendedType::Numeric(_) | ExtendedType::Real)) => kind
            .parse_text(&text)
            .map(Value::Typed)
            .map_err(|error| error.to_string()),
        DataType::Extended(
            kind @ (ExtendedType::Date
            | ExtendedType::Time { .. }
            | ExtendedType::TimeTz { .. }
            | ExtendedType::Timestamp { .. }
            | ExtendedType::TimestampTz { .. }
            | ExtendedType::Interval { .. }),
        ) => kind
            .parse_text(&text)
            .map(Value::Typed)
            .map_err(|error| error.to_string()),
        DataType::Date => ExtendedType::Date
            .parse_text(&text)
            .map(Value::Typed)
            .map_err(|error| error.to_string()),
        DataType::Time => ExtendedType::Time { precision: None }
            .parse_text(&text)
            .map(Value::Typed)
            .map_err(|error| error.to_string()),
        DataType::Timestamp => ExtendedType::Timestamp { precision: None }
            .parse_text(&text)
            .map(Value::Typed)
            .map_err(|error| error.to_string()),
        DataType::Json | DataType::Jsonb => serde_json::from_str(&text)
            .map(Value::Json)
            .map_err(|error| error.to_string()),
        DataType::Char {
            length: Some(length),
        } => {
            let width = usize::try_from(*length).map_err(|_| "char length overflow".to_string())?;
            let text = text.trim_end_matches(' ');
            let count = text.chars().count();
            Ok(Value::String(
                text.chars()
                    .chain(std::iter::repeat_n(' ', width.saturating_sub(count)))
                    .collect(),
            ))
        }
        _ => Ok(Value::String(text)),
    }?;
    Ok(converted)
}
