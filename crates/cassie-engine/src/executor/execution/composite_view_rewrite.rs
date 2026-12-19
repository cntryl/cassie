//! Keeps views working across `ALTER TYPE ... RENAME TO`, `SET SCHEMA` and
//! `RENAME ATTRIBUTE` of a composite type (#828).
//!
//! A view stores its definition as SQL text and binds types and attributes by
//! name, while PostgreSQL binds them by identity. The rewritten definitions are
//! published in the same transaction as the type, so a view never sees a type
//! name or attribute that no longer exists.

use crate::catalog::{parse_name, relation_database_name, CompositeTypeMeta, ParsedName, ViewMeta};
use cassie_catalog::object_identity::quote_identifier;
use cassie_ddl::domain_view_text::rewrite_cast_targets;

/// Whether the type name `raw` can denote `metadata`: the same unqualified
/// name, or the same name qualified by its schema (and database).
fn names_type(raw: &str, metadata: &CompositeTypeMeta) -> bool {
    let local = metadata.local_name();
    match parse_name(raw) {
        Ok(ParsedName::Unqualified(name)) => name == local,
        Ok(ParsedName::SchemaQualified { schema, name }) => {
            name == local && schema == metadata.schema_name()
        }
        Ok(ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        }) => name == local && schema == metadata.schema_name() && database == metadata.database,
        Err(_) => false,
    }
}

fn in_database(view: &ViewMeta, database: &str) -> bool {
    relation_database_name(&view.name).is_none_or(|name| name == database)
}

/// The views of the type's database whose casts to `current` now name `next`.
#[must_use]
pub(super) fn renamed_type_views(
    views: Vec<ViewMeta>,
    current: &CompositeTypeMeta,
    next: &CompositeTypeMeta,
) -> Vec<ViewMeta> {
    let replacement = format!(
        "{}.{}",
        quote_identifier(&next.schema_name()),
        quote_identifier(&next.local_name())
    );
    views
        .into_iter()
        .filter(|view| in_database(view, &current.database))
        .filter_map(|mut view| {
            view.query = rewrite_cast_targets(&view.query, &|name: &str| {
                names_type(name, current).then(|| replacement.clone())
            })?;
            Some(view)
        })
        .collect()
}
