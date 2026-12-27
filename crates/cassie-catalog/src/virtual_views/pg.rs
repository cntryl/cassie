//! Stable identities and row helpers for the `pg_catalog` views whose rows need
//! only the catalog, shared by the moved `pg` view modules and the engine's
//! session- and storage-backed `pg_catalog` builders.

use super::VirtualRow;
use crate::catalog::{relation_schema_name, Catalog, FieldConstraint, IndexMeta};
use cassie_core::types::Value;

pub mod acl;
pub mod attributes;
pub mod collation;
pub mod descriptions;
pub mod type_identity;
pub mod vector_catalogs;

/// `pg_am.oid` of the `columnar` table access method.
pub const COLUMNAR_ACCESS_METHOD_OID: i64 = 9301;
pub(super) const POSTGRES_ROLE_OID: i64 = 10;

#[must_use]
pub fn postgres_role_oid() -> i64 {
    POSTGRES_ROLE_OID
}

/// `pg_namespace.oid`: the schema's stored identity. `schema` is canonical
/// (`database.schema`) or one of the database-independent system schemas.
pub fn namespace_oid(catalog: &Catalog, schema: &str) -> i64 {
    crate::object_identity::stored_namespace_oid(catalog, schema).map_or_else(
        || stable_catalog_oid("namespace", schema, 50_000),
        i64::from,
    )
}

/// `pg_class.oid`: the relation's stored identity, which `regclass` shares.
pub fn relation_oid(catalog: &Catalog, name: &str) -> i64 {
    crate::object_identity::stored_relation_oid(catalog, name)
        .map_or_else(|| stable_catalog_oid("relation", name, 100_000), i64::from)
}

/// The canonical schema a canonical relation name belongs to.
#[must_use]
pub fn relation_namespace(relation: &str) -> String {
    crate::catalog::RelationId::parse_canonical(relation).map_or_else(
        || relation_schema_name(relation),
        |relation| crate::catalog::canonical_schema_name(&relation.database, &relation.schema),
    )
}

#[must_use]
pub fn database_oid(name: &str) -> i64 {
    stable_catalog_oid("relation", name, 100_000)
}

#[must_use]
pub fn index_oid(index: &IndexMeta) -> i64 {
    i64::from(crate::object_identity::catalog_index_oid(index))
}

#[must_use]
pub fn constraint_oid(collection: &str, constraint: &str) -> i64 {
    stable_catalog_oid("constraint", &format!("{collection}.{constraint}"), 300_000)
}

#[must_use]
pub fn stable_catalog_oid(kind: &str, name: &str, base: i64) -> i64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in kind
        .bytes()
        .chain(*b":")
        .chain(name.to_ascii_lowercase().bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    base + i64::try_from(hash % 800_000).unwrap_or(0)
}

#[must_use]
pub fn is_not_null(constraint: Option<&FieldConstraint>) -> bool {
    constraint.is_some_and(|constraint| constraint.not_null || constraint.primary_key)
}

#[must_use]
pub fn constraint_has_default(constraint: Option<&FieldConstraint>) -> bool {
    constraint.is_some_and(|constraint| {
        constraint.default_expression.is_some()
            || constraint.default_value.is_some()
            || constraint.generated.is_some()
    })
}

#[must_use]
pub fn row_sort_key(row: &VirtualRow) -> String {
    row.iter()
        .map(|(_, value)| match value {
            Value::String(value) => value.clone(),
            Value::Int64(value) => value.to_string(),
            Value::Null => String::new(),
            Value::Bool(value) => value.to_string(),
            Value::Float64(value) => value.to_string(),
            Value::Vector(value) => format!("{:?}", value.values),
            Value::Json(value) => value.to_string(),
            Value::Array(value) => value.to_storage_json().to_string(),
            Value::Typed(value) => value.text(),
        })
        .collect::<Vec<_>>()
        .join("\u{1f}")
}
