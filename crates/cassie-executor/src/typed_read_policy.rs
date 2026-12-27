//! Typed policy for the row and lane carriers used by read operators.

use cassie_core::types::{row_identity::is_row_identity_column, DataType, ExtendedType, Value};

/// The typed conversion used when a row cursor supplies a field lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowLaneConversion {
    /// The lane carrier already has the value representation required by the operator.
    Native,
    /// The lane holds the stored text, which must be converted into the typed value.
    Text,
}

/// Selects the row-lane conversion for a requested field and type.
#[must_use]
pub fn row_lane_conversion(field: &str, data_type: &DataType) -> Option<RowLaneConversion> {
    if is_row_identity_column(field) {
        return None;
    }
    match data_type {
        DataType::SmallInt
        | DataType::Int
        | DataType::BigInt
        | DataType::Boolean
        | DataType::Float
        | DataType::Text
        | DataType::Varchar { .. }
        | DataType::Char { .. }
        | DataType::Extended(
            ExtendedType::Real | ExtendedType::Numeric(_) | ExtendedType::TimestampTz { .. },
        ) => Some(RowLaneConversion::Native),
        DataType::Date | DataType::Time | DataType::Timestamp | DataType::Uuid => {
            Some(RowLaneConversion::Text)
        }
        _ => None,
    }
}

/// The lane for each field in a complete proven row, ordered by schema field.
#[derive(Debug, PartialEq, Eq)]
pub struct ProvenLayout {
    lanes: Vec<usize>,
}

impl ProvenLayout {
    /// Resolves a complete plain-typed schema against the stored field names.
    ///
    /// Stored names are matched exactly and retain schema order in the result.
    /// A partial row, reserved identity, or field requiring general typed
    /// conversion declines the direct path.
    #[must_use]
    pub fn resolve<'a>(
        stored_names: &[String],
        schema_fields: impl ExactSizeIterator<Item = (&'a str, &'a DataType)>,
    ) -> Option<Self> {
        if stored_names.len() != schema_fields.len() {
            return None;
        }
        let lanes = schema_fields
            .map(|(name, data_type)| {
                let plain = matches!(
                    data_type,
                    DataType::Boolean
                        | DataType::SmallInt
                        | DataType::Int
                        | DataType::BigInt
                        | DataType::Text
                        | DataType::Date
                );
                if !plain || is_row_identity_column(name) {
                    return None;
                }
                stored_names.iter().position(|stored| stored == name)
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { lanes })
    }

    /// Returns the stored lane for a schema field.
    ///
    /// # Panics
    /// Panics when `field` is outside the resolved schema.
    #[must_use]
    pub fn lane(&self, field: usize) -> usize {
        self.lanes[field]
    }
}

/// The scalar carrier produced by a proven row read.
#[derive(Debug, PartialEq, Eq)]
pub enum ProvenValue {
    /// A stored SQL NULL.
    Null,
    /// An integer carrier.
    Integer(i64),
    /// A Boolean carrier.
    Boolean(bool),
    /// A text carrier.
    Text(String),
}

/// Converts a proven scalar when its carrier is identical to the typed value.
///
/// # Errors
/// Returns the original value on a carrier or type mismatch so the caller
/// can apply the general stored-value conversion.
pub fn direct_proven_value(value: ProvenValue, data_type: &DataType) -> Result<Value, ProvenValue> {
    match (value, data_type) {
        (ProvenValue::Null, _) => Ok(Value::Null),
        (ProvenValue::Integer(value), DataType::SmallInt | DataType::Int | DataType::BigInt) => {
            Ok(Value::Int64(value))
        }
        (ProvenValue::Boolean(value), DataType::Boolean) => Ok(Value::Bool(value)),
        (ProvenValue::Text(value), DataType::Text) => Ok(Value::String(value)),
        (value, _) => Err(value),
    }
}

#[cfg(test)]
#[path = "typed_read_policy_tests.rs"]
mod tests;
