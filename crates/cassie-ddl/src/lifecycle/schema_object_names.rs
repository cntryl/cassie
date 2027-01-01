//! Schema membership and renaming of stored relation names (#1255 schema DDL).
//!
//! These rules read only the canonical name grammar in `cassie_core`, so a
//! schema rename can be decided without storage or a session.

use std::collections::HashMap;
use std::hash::BuildHasher;

use cassie_core::catalog::scope::{
    canonical_relation_name, local_name, parse_name, schema_database_name, ParsedName,
    DEFAULT_SCHEMA,
};

/// Whether the stored relation `name` belongs to `schema`.
#[must_use]
pub fn object_in_schema(name: &str, schema: &str) -> bool {
    let (object_database, object_schema) = match parse_name(name) {
        Ok(ParsedName::DatabaseQualified {
            database, schema, ..
        }) => (Some(database), schema),
        Ok(ParsedName::SchemaQualified { schema, .. }) => (None, schema),
        Ok(ParsedName::Unqualified(_)) => (None, DEFAULT_SCHEMA.to_owned()),
        Err(_) => return false,
    };
    // `s1` and `"S1"` are two schemas; stored names have their exact case.
    if local_name(schema) != object_schema {
        return false;
    }

    let target_database = schema_database_name(schema);
    target_database.as_ref().is_none_or(|database| {
        object_database
            .as_ref()
            .is_none_or(|object_database| object_database.eq_ignore_ascii_case(database))
    })
}

/// `name` moved from its schema into `next_schema`, keeping its local name.
#[must_use]
pub fn rewrite_relation_name_for_schema(
    name: &str,
    _current_schema: &str,
    next_schema: &str,
) -> String {
    match parse_name(name) {
        Ok(ParsedName::DatabaseQualified { database, .. }) => {
            canonical_relation_name(&database, &local_name(next_schema), &local_name(name))
        }
        Ok(ParsedName::SchemaQualified { .. }) => {
            format!("{}.{}", local_name(next_schema), local_name(name))
        }
        _ => name.to_string(),
    }
}

/// `name` after a schema rename: an explicit entry in `relation_renames` wins,
/// otherwise a name in `current_schema` moves to `next_schema`.
#[must_use]
pub fn rewrite_relation_name_from_map<S: BuildHasher>(
    name: &str,
    relation_renames: &HashMap<String, String, S>,
    current_schema: &str,
    next_schema: &str,
) -> String {
    relation_renames.get(name).cloned().unwrap_or_else(|| {
        if object_in_schema(name, current_schema) {
            rewrite_relation_name_for_schema(name, current_schema, next_schema)
        } else {
            name.to_string()
        }
    })
}
