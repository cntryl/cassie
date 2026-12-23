//! The key a row reserves in a single-column unique constraint.
//!
//! Writes, constraint backfills, domain changes and the engine's own checks
//! all have to agree on it: two rows are duplicates exactly when these keys
//! are equal.

use cassie_core::types::DataType;

use super::scalar_indexes::{canonical_field_value, index_key_field_value};
use super::RowSchema;

/// The value `payload` holds in the constrained column, in key form. `None`
/// means that no other row can duplicate it.
///
/// `payload` may still carry a value as it was written, such as `2` in a
/// double precision column; the key is the one its stored form has.
#[doc(hidden)]
#[must_use]
pub fn unique_constraint_key_value(
    field: &str,
    nulls_are_equal: bool,
    row_schema: &RowSchema,
    payload: &serde_json::Value,
) -> Option<serde_json::Value> {
    let data_type = row_schema
        .active_field(field)
        .map(|field| field.data_type.flattened());
    let is_json = matches!(data_type, Some(DataType::Json | DataType::Jsonb));
    let Some(value) = payload.get(field) else {
        // A row without the field holds SQL NULL in it. In a JSON column that
        // is not the same as a stored JSON null.
        return (nulls_are_equal && !is_json).then_some(serde_json::Value::Null);
    };
    if value.is_null() && !nulls_are_equal && !is_json {
        return None;
    }
    let canonical = data_type.and_then(|data_type| canonical_field_value(data_type, value));
    Some(index_key_field_value(
        row_schema,
        field,
        canonical.as_ref().unwrap_or(value),
    ))
}

/// [`unique_constraint_key_value`] for a declared constraint.
pub(super) fn constraint_key_value<A>(
    constraint: &super::FieldConstraint<A>,
    row_schema: &RowSchema,
    payload: &serde_json::Value,
) -> Option<serde_json::Value> {
    use cassie_core::catalog::declarations::UniqueNullPolicy;
    unique_constraint_key_value(
        &constraint.field,
        constraint.unique_null_policy == UniqueNullPolicy::NotDistinct,
        row_schema,
        payload,
    )
}
