//! Schema field lookup by SQL column reference, without allocating for the
//! common plain-identifier spelling.
//!
//! The canonical lookup key of a reference is that of its last component.
//! For a plain identifier (`[a-z_][a-z0-9_]*`, optionally behind one plain
//! qualifier) the key is the identifier itself, and a stored field name has
//! that key exactly when it equals it: any other stored spelling keys to a
//! quoted, upper-case or non-plain form. Every other reference keeps the
//! general matcher.

use super::{CollectionSchema, DataType};

/// The type of the first schema field `field` names.
pub(crate) fn field_data_type<'a>(
    schema: Option<&'a CollectionSchema>,
    field: &str,
) -> Option<&'a DataType> {
    let schema = schema?;
    if let Some(key) = plain_field_key(field) {
        return schema
            .fields
            .iter()
            .find(|entry| entry.name == key)
            .map(|entry| &entry.data_type);
    }
    let reference = crate::sql::ColumnIdentifierPath::parse(field).ok()?;
    schema
        .fields
        .iter()
        .find(|entry| reference.matches_field_name(&entry.name))
        .map(|entry| &entry.data_type)
}

/// The lookup key of a plain, optionally singly qualified, identifier.
pub(super) fn plain_field_key(field: &str) -> Option<&str> {
    let key = match field.split_once('.') {
        Some((qualifier, key)) if is_plain(qualifier) => key,
        Some(_) => return None,
        None => field,
    };
    is_plain(key).then_some(key)
}

fn is_plain(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte == b'_' || byte.is_ascii_lowercase())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

#[cfg(test)]
#[path = "field_lookup_tests.rs"]
mod tests;
