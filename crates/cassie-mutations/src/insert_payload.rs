//! Typed INSERT cells and payload shaping shared with the engine adapter.

use std::collections::HashMap;

use cassie_core::types::{DataType, Value};
use cassie_sql::column_identifier::ColumnIdentifierPath;

/// A cell retains whether SQL supplied `DEFAULT`, a typed value, or an
/// untyped string literal that must take the destination column's type.
#[derive(Debug, Clone, PartialEq)]
pub enum InsertValue {
    /// The caller requested the target column's default.
    Default,
    /// A value whose SQL type is already known.
    Value(Value),
    /// An untyped string literal that uses the target column's type.
    UnknownLiteral(Value),
}

impl InsertValue {
    /// Returns the supplied value for memory accounting before defaults run.
    #[must_use]
    pub fn as_value(&self) -> Option<&Value> {
        match self {
            Self::Default => None,
            Self::Value(value) | Self::UnknownLiteral(value) => Some(value),
        }
    }
}

/// Describes how an INSERT cell reached the value encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertValueKind {
    Typed,
    UnknownLiteral,
}

/// Build an INSERT document while leaving expression coercion and default
/// lookup with the engine, which owns the active catalog and SQL evaluator.
///
/// `apply_defaults` receives the explicit JSON SQL-NULL fields separately so
/// an explicit null can suppress a column default while `DEFAULT` remains an
/// absent key.
///
/// # Errors
/// Returns the value encoder or default applicator's error unchanged.
pub fn build_insert_payload<F, E>(
    fields: &[F],
    row: &[InsertValue],
    field_name: impl Fn(&F) -> &str,
    field_type: impl Fn(&F) -> &DataType,
    mut encode_value: impl FnMut(&F, &Value, InsertValueKind) -> Result<serde_json::Value, E>,
    apply_defaults: impl FnOnce(serde_json::Value, &[&str]) -> Result<serde_json::Value, E>,
) -> Result<serde_json::Value, E> {
    let mut object = serde_json::Map::with_capacity(fields.len());
    let mut explicit_json_nulls = Vec::new();
    for (field, cell) in fields.iter().zip(row) {
        let (value, kind) = match cell {
            InsertValue::Default => continue,
            InsertValue::Value(value) => (value, InsertValueKind::Typed),
            InsertValue::UnknownLiteral(value) => (value, InsertValueKind::UnknownLiteral),
        };
        if field_type(field).is_json() && matches!(value, Value::Null) {
            explicit_json_nulls.push(field_name(field));
        }
        let name = field_name(field);
        let encoded = encode_value(field, value, kind)?;
        object.insert(name.to_owned(), encoded);
    }
    apply_defaults(serde_json::Value::Object(object), &explicit_json_nulls)
}

/// Create the qualified local arguments available as `EXCLUDED.<column>`.
///
/// The engine admits this map's memory before calling the function and
/// supplies the JSON-to-SQL conversion that needs execution-specific typed
/// value support.
#[must_use]
pub fn build_excluded_arguments<F>(
    payload: &serde_json::Value,
    fields: &[F],
    field_name: impl Fn(&F) -> &str,
    field_type: impl Fn(&F) -> &DataType,
    mut decode_value: impl FnMut(&serde_json::Value, Option<&DataType>) -> Value,
) -> HashMap<String, Value> {
    let Some(object) = payload.as_object() else {
        return HashMap::new();
    };
    let mut output = HashMap::with_capacity(object.len());

    for field in fields
        .iter()
        .filter(|field| !object.contains_key(field_name(field)))
    {
        let key = ColumnIdentifierPath::stored_field_key(field_name(field));
        output.insert(format!("excluded.{key}"), Value::Null);
    }
    for (name, value) in object {
        let declared_type = fields
            .iter()
            .find(|field| field_name(field) == name.as_str())
            .map(&field_type);
        let value = decode_value(value, declared_type);
        let key = ColumnIdentifierPath::stored_field_key(name);
        output.insert(format!("excluded.{key}"), value);
    }
    output
}
