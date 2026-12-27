//! Finite built-in procedure metadata from the pinned PostgreSQL identity table,
//! and the languages that `pg_proc.prolang` refers to.

use crate::builtin_identity::builtin_identities;
use crate::catalog::Catalog;
use crate::object_identity::{normal_oid, ObjectScope};
use crate::virtual_views::VirtualRow;
use crate::LookupScope;
use cassie_core::types::{DataType, ObjectIdKind, SqlArray, Value};

/// The languages of `pg_language`, with PostgreSQL's object identifiers.
const INTERNAL: i64 = 12;
const C: i64 = 13;
const SQL: i64 = 14;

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
        ("prolang".to_owned(), DataType::ObjectId(ObjectIdKind::Oid)),
        ("proowner".to_owned(), DataType::ObjectId(ObjectIdKind::Oid)),
        ("provolatile".to_owned(), DataType::Text),
        ("proparallel".to_owned(), DataType::Text),
        ("prosecdef".to_owned(), DataType::Boolean),
        ("proleakproof".to_owned(), DataType::Boolean),
        ("prosrc".to_owned(), DataType::Text),
        (
            "proacl".to_owned(),
            DataType::Array(Box::new(DataType::Text)),
        ),
    ]
}

/// The columns about the execution of a routine. Those that Cassie does not know
/// for a built-in function, its volatility and parallel safety, are NULL.
fn execution(volatility: Option<char>, source: String) -> VirtualRow {
    let text =
        |value: Option<char>| value.map_or(Value::Null, |value| Value::String(value.to_string()));
    vec![
        (
            "proowner".into(),
            Value::Int64(super::pg::postgres_role_oid()),
        ),
        ("provolatile".into(), text(volatility)),
        // PostgreSQL's default for a function that says nothing else.
        ("proparallel".into(), text(volatility.map(|_| 'u'))),
        ("prosecdef".into(), Value::Bool(false)),
        ("proleakproof".into(), Value::Bool(false)),
        ("prosrc".into(), Value::String(source)),
        ("proacl".into(), Value::Null),
    ]
}

/// The columns about the arguments of a routine.
fn arguments(types: &[u32], names: &[String], returns_set: bool) -> VirtualRow {
    let listed = types
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    let names = if names.iter().all(String::is_empty) {
        Value::Null
    } else {
        SqlArray::from_elements(names.iter().cloned().map(Value::String).collect())
            .map_or(Value::Null, Value::Array)
    };
    vec![
        ("proretset".into(), Value::Bool(returns_set)),
        (
            "pronargs".into(),
            Value::Int64(i64::try_from(types.len()).unwrap_or(i64::MAX)),
        ),
        ("proargtypes".into(), Value::String(listed)),
        ("proargnames".into(), names),
    ]
}

#[must_use]
pub fn language_schema() -> Vec<(String, DataType)> {
    vec![
        ("oid".to_owned(), DataType::ObjectId(ObjectIdKind::Oid)),
        ("lanname".to_owned(), DataType::Text),
    ]
}

#[must_use]
pub fn language_rows() -> Vec<VirtualRow> {
    [(INTERNAL, "internal"), (C, "c"), (SQL, "sql")]
        .into_iter()
        .map(|(oid, name)| {
            vec![
                ("oid".into(), Value::Int64(oid)),
                ("lanname".into(), Value::String(name.to_owned())),
            ]
        })
        .collect()
}

#[must_use]
pub fn rows(catalog: &Catalog, current_database: Option<&str>) -> Vec<VirtualRow> {
    let mut rows = builtin_identities()
        .procs
        .iter()
        .map(|procedure| {
            let mut row = vec![
                ("oid".into(), Value::Int64(i64::from(procedure.oid))),
                ("proname".into(), Value::String(procedure.name.clone())),
                (
                    "prorettype".into(),
                    Value::Int64(i64::from(procedure.return_type)),
                ),
                ("pronamespace".into(), Value::Int64(11)),
                ("prokind".into(), Value::String(procedure.kind.to_string())),
                ("prolang".into(), Value::Int64(INTERNAL)),
            ];
            row.extend(execution(None, procedure.name.clone()));
            row.extend(arguments(
                &procedure.argument_types,
                &[],
                procedure.returns_set,
            ));
            row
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
        for (object_id, input) in [
            (extension.digest_text_object_id, 25),
            (extension.digest_bytea_object_id, 17),
        ] {
            let Some(object_id) = object_id else {
                continue;
            };
            let Some(oid) = normal_oid(object_id) else {
                continue;
            };
            let mut row = vec![
                ("oid".into(), Value::Int64(i64::from(oid))),
                ("proname".into(), Value::String("digest".to_owned())),
                ("prorettype".into(), Value::Int64(17)),
                ("pronamespace".into(), Value::Int64(i64::from(namespace))),
                ("prokind".into(), Value::String("f".to_owned())),
                ("prolang".into(), Value::Int64(C)),
            ];
            row.extend(execution(Some('i'), "pg_digest".to_owned()));
            row.extend(arguments(&[input, 25], &[], false));
            rows.push(row);
        }
    }
    let scope = LookupScope {
        database: current_database.unwrap_or_default(),
        search_path: &[],
        enforce_database_scope: true,
    };
    for routine in ObjectScope::new(catalog, scope).described_routines() {
        let mut row = vec![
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
            ("prolang".into(), Value::Int64(SQL)),
        ];
        row.extend(execution(Some(routine.volatility), routine.body));
        // An argument with a default value is not supported.
        row.push(("pronargdefaults".into(), Value::Int64(0)));
        row.extend(arguments(
            &routine.argument_types,
            &routine.argument_names,
            false,
        ));
        rows.push(row);
    }
    rows
}
