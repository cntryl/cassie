//! Finite built-in procedure metadata from the pinned PostgreSQL identity table.

use crate::builtin_identity::builtin_identities;
use crate::catalog::Catalog;
use crate::object_identity::{normal_oid, ObjectScope};
use crate::virtual_views::VirtualRow;
use crate::LookupScope;
use cassie_core::types::{DataType, ObjectIdKind, Value};

#[must_use]
pub fn schema() -> Vec<(String, DataType)> {
    vec![
        ("oid".to_owned(), DataType::ObjectId(ObjectIdKind::Oid)),
        ("proname".to_owned(), DataType::Text),
        (
            "prorettype".to_owned(),
            DataType::ObjectId(ObjectIdKind::Oid),
        ),
        (
            "pronamespace".to_owned(),
            DataType::ObjectId(ObjectIdKind::Oid),
        ),
        ("prokind".to_owned(), DataType::Text),
    ]
}

#[must_use]
pub fn rows(catalog: &Catalog, current_database: Option<&str>) -> Vec<VirtualRow> {
    let mut rows = builtin_identities()
        .procs
        .iter()
        .map(|procedure| {
            vec![
                ("oid".into(), Value::Int64(i64::from(procedure.oid))),
                ("proname".into(), Value::String(procedure.name.clone())),
                (
                    "prorettype".into(),
                    Value::Int64(i64::from(procedure.return_type)),
                ),
                ("pronamespace".into(), Value::Int64(11)),
                ("prokind".into(), Value::String(procedure.kind.to_string())),
            ]
        })
        .collect::<Vec<_>>();
    let extensions = current_database.map_or_else(
        || catalog.list_extensions(),
        |database| catalog.list_extensions_for_database(database),
    );
    for extension in extensions {
        if !extension.name.eq_ignore_ascii_case("pgcrypto") {
            continue;
        }
        let Some(namespace) =
            crate::object_identity::stored_namespace_oid(catalog, &extension.schema)
        else {
            continue;
        };
        for object_id in [
            extension.digest_text_object_id,
            extension.digest_bytea_object_id,
        ]
        .into_iter()
        .flatten()
        {
            let Some(oid) = normal_oid(object_id) else {
                continue;
            };
            rows.push(vec![
                ("oid".into(), Value::Int64(i64::from(oid))),
                ("proname".into(), Value::String("digest".to_owned())),
                ("prorettype".into(), Value::Int64(17)),
                ("pronamespace".into(), Value::Int64(i64::from(namespace))),
                ("prokind".into(), Value::String("f".to_owned())),
            ]);
        }
    }
    let scope = LookupScope {
        database: current_database.unwrap_or_default(),
        search_path: &[],
        enforce_database_scope: true,
    };
    for routine in ObjectScope::new(catalog, scope).described_routines() {
        rows.push(vec![
            ("oid".into(), Value::Int64(i64::from(routine.oid))),
            ("proname".into(), Value::String(routine.name)),
            (
                "prorettype".into(),
                Value::Int64(i64::from(routine.return_type)),
            ),
            (
                "pronamespace".into(),
                Value::Int64(i64::from(routine.namespace_oid)),
            ),
            ("prokind".into(), Value::String(routine.kind.to_string())),
        ]);
    }
    rows
}
