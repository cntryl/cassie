use super::Cassie;
use crate::types::extended::index_key;

/// Canonicalizes a field probe the same way scalar-index keys are stored.
/// The column type of a probe. `numeric` and `real` columns are also found by
/// their exact stored name, so a dotted quoted column name still gets key text.
pub(super) fn probe_field_type(
    cassie: &Cassie,
    collection: &str,
    field: &str,
) -> Option<crate::types::DataType> {
    use crate::types::extended::ExtendedType;
    cassie.catalog.field_type(collection, field).or_else(|| {
        cassie
            .catalog
            .get_schema(collection)?
            .fields
            .into_iter()
            .find(|entry| entry.name == field)
            .map(|entry| entry.data_type)
            .filter(|data_type| {
                matches!(
                    data_type,
                    crate::types::DataType::Extended(ExtendedType::Numeric(_) | ExtendedType::Real)
                )
            })
    })
}

pub(super) fn canonicalize_index_probe_value(
    cassie: &Cassie,
    collection: &str,
    field: &str,
    value: &mut serde_json::Value,
) {
    if let Some(data_type) = probe_field_type(cassie, collection, field) {
        canonicalize_typed_index_probe(&data_type, value);
    }
}

pub(super) fn canonicalize_typed_index_probe(
    data_type: &crate::types::DataType,
    value: &mut serde_json::Value,
) {
    match data_type {
        crate::types::DataType::Float => {
            super::index_read::canonicalize_float_number(value);
        }
        crate::types::DataType::Extended(crate::types::extended::ExtendedType::Numeric(_)) => {
            if let Some(key) = index_key::numeric_index_carrier(value) {
                *value = key;
            }
        }
        crate::types::DataType::Extended(crate::types::extended::ExtendedType::Real) => {
            if let Some(key) = index_key::real_probe_index_carrier(value) {
                *value = key;
            }
        }
        crate::types::DataType::Extended(crate::types::extended::ExtendedType::Interval {
            ..
        }) => {
            if let Some(key) = index_key::interval_index_carrier(value) {
                *value = key;
            }
        }
        crate::types::DataType::Char { .. } => {
            canonicalize_char_text(value);
        }
        data_type if index_key::is_keyed_by_date(data_type) => {
            if let Some(key) = date_probe_key(data_type, value) {
                *value = key;
            }
        }
        _ => {}
    }
}

/// CHAR keys drop the trailing blanks that its comparison ignores.
fn canonicalize_char_text(value: &mut serde_json::Value) {
    let Some(text) = value.as_str() else {
        return;
    };
    let canonical = crate::types::char_text::canonical_char_text(text);
    if canonical.len() < text.len() {
        *value = serde_json::Value::String(canonical.to_owned());
    }
}

/// The key of a date or timestamp constant. `None` when it is not a valid one,
/// or names a different instant in every session.
pub(super) fn date_probe_key(
    data_type: &crate::types::DataType,
    value: &serde_json::Value,
) -> Option<serde_json::Value> {
    let text = value.as_str()?;
    let canonical = match data_type.flattened() {
        crate::types::DataType::Date => crate::types::temporal::canonical_date(text).ok()?,
        crate::types::DataType::Timestamp => {
            crate::types::temporal::canonical_timestamp(text).ok()?
        }
        _ if index_key::is_canonical_timestamptz(value) => text.to_owned(),
        _ => return None,
    };
    let canonical = serde_json::Value::String(canonical);
    Some(index_key::date_index_carrier(&canonical).unwrap_or(canonical))
}

/// Whether converting a SQL comparison probe to its stored key shape is exact.
/// FLOAT probes must not round an integer.
pub(super) fn probe_comparison_is_exact(
    cassie: &Cassie,
    collection: &str,
    field: &str,
    value: &serde_json::Value,
) -> bool {
    match probe_field_type(cassie, collection, field) {
        Some(crate::types::DataType::Float) => value.as_i64().is_none_or(|integer| {
            value.as_f64().is_some_and(|float| {
                crate::types::semantic::compare_numeric_values(
                    &crate::types::Value::Int64(integer),
                    &crate::types::Value::Float64(float),
                ) == Some(std::cmp::Ordering::Equal)
            })
        }),
        // An enum key is its member id: only a stored-form probe is exact; a label
        // is resolved by the SQL filter. Enum arrays always use the SQL filter.
        Some(crate::types::DataType::Enum(_)) => {
            crate::types::EnumValue::storage_member_id(value).is_some()
        }
        Some(crate::types::DataType::Extended(crate::types::extended::ExtendedType::Numeric(
            _,
        ))) => index_key::numeric_probe_is_lossless(value),
        Some(crate::types::DataType::Extended(crate::types::extended::ExtendedType::Real)) => {
            index_key::real_probe_index_carrier(value).is_some()
        }
        Some(data_type) if index_key::is_keyed_by_date(&data_type) => {
            value.is_null() || date_probe_key(&data_type, value).is_some()
        }
        // A CHAR key has no trailing blanks, like its probe. A name `field_type`
        // cannot resolve (a dotted quoted column) keeps its legacy exact probe;
        // `probe_field_type` resolves the types that need keys.
        Some(crate::types::DataType::Char { .. }) | None => true,
        Some(data_type) => {
            cassie_ddl::lifecycle::index_key_order::key_order_matches_value_order(&data_type)
        }
    }
}
