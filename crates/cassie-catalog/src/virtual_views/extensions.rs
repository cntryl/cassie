//! Finite extension catalog rows for the selected built-in profiles.
use crate::catalog::Catalog;
use crate::object_identity::normal_oid;
use cassie_core::types::{DataType, ObjectIdKind, Value};

use super::VirtualRow;

#[must_use]
pub fn installed_schema() -> Vec<(String, DataType)> {
    vec![
        oid("oid"),
        ("extname".to_owned(), DataType::Name),
        oid("extowner"),
        oid("extnamespace"),
        ("extrelocatable".to_owned(), DataType::Boolean),
        ("extversion".to_owned(), DataType::Text),
    ]
}

#[must_use]
pub fn available_schema() -> Vec<(String, DataType)> {
    vec![
        ("name".to_owned(), DataType::Name),
        ("default_version".to_owned(), DataType::Text),
        ("installed_version".to_owned(), DataType::Text),
    ]
}

#[must_use]
pub fn installed_rows(catalog: &Catalog, current_database: Option<&str>) -> Vec<VirtualRow> {
    let extensions = current_database.map_or_else(
        || catalog.list_extensions(),
        |database| catalog.list_extensions_for_database(database),
    );
    extensions
        .into_iter()
        .filter_map(|extension| {
            let oid = normal_oid(extension.object_id)?;
            let namespace_oid =
                crate::object_identity::stored_namespace_oid(catalog, &extension.schema)?;
            Some(vec![
                ("oid".into(), Value::Int64(i64::from(oid))),
                ("extname".into(), Value::String(extension.name)),
                (
                    "extowner".into(),
                    Value::Int64(i64::from(extension.owner_oid)),
                ),
                (
                    "extnamespace".into(),
                    Value::Int64(i64::from(namespace_oid)),
                ),
                ("extrelocatable".into(), Value::Bool(true)),
                ("extversion".into(), Value::String(extension.version)),
            ])
        })
        .collect()
}

/// The extensions of the built-in profile: name, version and description.
const AVAILABLE: [(&str, &str, &str); 2] = [
    ("pgcrypto", "1.4", "cryptographic functions"),
    (
        "vector",
        "0.8.7",
        "vector data type and ivfflat and hnsw access methods",
    ),
];

/// The rows of the function `pg_available_extensions()`.
#[must_use]
pub fn available_function_rows() -> Vec<VirtualRow> {
    AVAILABLE
        .into_iter()
        .map(|(name, version, comment)| {
            vec![
                ("name".into(), Value::String(name.to_owned())),
                ("default_version".into(), Value::String(version.to_owned())),
                ("comment".into(), Value::String(comment.to_owned())),
            ]
        })
        .collect()
}

#[must_use]
pub fn available_rows(catalog: &Catalog, current_database: Option<&str>) -> Vec<VirtualRow> {
    AVAILABLE
        .into_iter()
        .map(|(name, version, _)| {
            let installed_version = current_database
                .and_then(|database| catalog.get_extension(database, name))
                .map_or(Value::Null, |extension| Value::String(extension.version));
            vec![
                ("name".into(), Value::String(name.to_owned())),
                ("default_version".into(), Value::String(version.to_owned())),
                ("installed_version".into(), installed_version),
            ]
        })
        .collect()
}

fn oid(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::ObjectId(ObjectIdKind::Oid))
}
