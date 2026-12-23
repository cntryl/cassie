//! Column schema and cell builders shared by the virtual catalog views.

use cassie_core::types::{ColumnName, DataType, ObjectIdKind, Value};

/// A text column in a virtual relation schema.
#[must_use]
pub fn text(name: &str) -> (String, DataType) {
    (name.to_string(), DataType::Text)
}

/// An integer column in a virtual relation schema.
#[must_use]
pub fn int(name: &str) -> (String, DataType) {
    (name.to_string(), DataType::Int)
}

/// A boolean column in a virtual relation schema.
#[must_use]
pub fn bool(name: &str) -> (String, DataType) {
    (name.to_string(), DataType::Boolean)
}

/// An `oid` column in a virtual relation schema.
#[must_use]
pub fn oid(name: &str) -> (String, DataType) {
    (name.to_string(), DataType::ObjectId(ObjectIdKind::Oid))
}

/// A string cell.
#[must_use]
pub fn string(name: &str, value: impl Into<String>) -> (ColumnName, Value) {
    (name.to_string().into(), Value::String(value.into()))
}

/// An integer cell; values outside the `i64` range saturate to `i64::MAX`.
#[must_use]
pub fn int_value<T>(name: &str, value: T) -> (ColumnName, Value)
where
    T: TryInto<i64>,
{
    (
        name.to_string().into(),
        Value::Int64(value.try_into().unwrap_or(i64::MAX)),
    )
}

/// A boolean cell.
#[must_use]
pub fn bool_value(name: &str, value: bool) -> (ColumnName, Value) {
    (name.to_string().into(), Value::Bool(value))
}

/// An `oid` cell.
#[must_use]
pub fn oid_value(name: &str, value: i64) -> (ColumnName, Value) {
    (name.to_owned().into(), Value::Int64(value))
}

/// A string cell from a borrowed value.
#[must_use]
pub fn string_value(name: &str, value: &str) -> (ColumnName, Value) {
    (name.to_owned().into(), Value::String(value.to_owned()))
}

/// A string cell that is `NULL` when the value is absent.
#[must_use]
pub fn optional_string(name: &str, value: Option<String>) -> (ColumnName, Value) {
    (
        name.to_string().into(),
        value.map_or(Value::Null, Value::String),
    )
}

/// An integer cell that is `NULL` when the value is absent.
#[must_use]
pub fn optional_i64(name: &str, value: Option<i64>) -> (ColumnName, Value) {
    (
        name.to_string().into(),
        value.map_or(Value::Null, Value::Int64),
    )
}
