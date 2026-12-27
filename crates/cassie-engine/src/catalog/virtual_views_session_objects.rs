//! `pg_cursors` and `pg_prepared_statements`: the current session's open
//! cursors and its SQL and protocol prepared statements.
//!
//! `parameter_types` and `result_types` are shown as `text` in PostgreSQL's
//! `{type,...}` array spelling rather than as `regtype[]`.

use super::VirtualRow;
use crate::app::CassieSession;
use crate::catalog::object_identity::ObjectScope;
use crate::catalog::Catalog;
use crate::types::extended::ExtendedType;
use crate::types::typed::TypedValue;
use crate::types::{ColumnName, DataType, ObjectIdKind, Value};
use cassie_catalog::LookupScope;

const CURSORS: &str = "pg_catalog.pg_cursors";
const PREPARED: &str = "pg_catalog.pg_prepared_statements";

fn timestamptz() -> DataType {
    DataType::Extended(ExtendedType::TimestampTz { precision: None })
}

pub(super) fn schema_factory(name: &str) -> Option<super::virtual_views_schema::SchemaFactory> {
    match name {
        CURSORS => Some(|| {
            own_columns(vec![
                ("name", DataType::Text),
                ("statement", DataType::Text),
                ("is_holdable", DataType::Boolean),
                ("is_binary", DataType::Boolean),
                ("is_scrollable", DataType::Boolean),
                ("creation_time", timestamptz()),
            ])
        }),
        PREPARED => Some(|| {
            own_columns(vec![
                ("name", DataType::Text),
                ("statement", DataType::Text),
                ("prepare_time", timestamptz()),
                ("parameter_types", DataType::Text),
                ("result_types", DataType::Text),
                ("from_sql", DataType::Boolean),
                ("generic_plans", DataType::BigInt),
                ("custom_plans", DataType::BigInt),
            ])
        }),
        _ => None,
    }
}

fn own_columns(columns: Vec<(&str, DataType)>) -> Vec<(String, DataType)> {
    columns
        .into_iter()
        .map(|(name, data_type)| (name.to_string(), data_type))
        .collect()
}

/// The name of a parameter's type. A parameter of unknown type is a text.
fn parameter_type(scope: &ObjectScope<'_>, oid: i32) -> String {
    let oid = match u32::try_from(oid) {
        Ok(0 | 705) | Err(_) => 25,
        Ok(oid) => oid,
    };
    scope.label(ObjectIdKind::RegType, oid)
}

pub(super) fn rows(
    catalog: &Catalog,
    name: &str,
    current_database: Option<&str>,
    session: Option<&CassieSession>,
) -> Option<Vec<VirtualRow>> {
    if !matches!(name, CURSORS | PREPARED) {
        return None;
    }
    let Some(session) = session else {
        return Some(Vec::new());
    };
    let search_path = session.cached_search_path();
    let scope = ObjectScope::new(
        catalog,
        LookupScope {
            database: current_database.unwrap_or("postgres"),
            search_path: &search_path,
            enforce_database_scope: current_database.is_some(),
        },
    );
    Some(session.with_session_objects(|objects| {
        if name == CURSORS {
            objects
                .cursors()
                .map(|(name, cursor)| {
                    vec![
                        text("name", name),
                        text("statement", &cursor.statement_text),
                        boolean("is_holdable", cursor.options.hold),
                        boolean("is_binary", cursor.options.binary),
                        boolean("is_scrollable", cursor.options.scroll),
                        timestamp("creation_time", cursor.creation_time),
                    ]
                })
                .collect()
        } else {
            objects
                .prepared_statements()
                .map(|(name, prepared)| {
                    let parameters = prepared
                        .parameter_oids
                        .iter()
                        .map(|oid| parameter_type(&scope, *oid))
                        .collect::<Vec<_>>();
                    vec![
                        text("name", name),
                        text("statement", &prepared.statement_text),
                        timestamp("prepare_time", prepared.prepare_time),
                        text("parameter_types", &array_text(&parameters)),
                        text("result_types", &array_text(&prepared.result_types)),
                        boolean("from_sql", prepared.wire_id.is_none()),
                        ("generic_plans".into(), Value::Int64(0)),
                        ("custom_plans".into(), Value::Int64(0)),
                    ]
                })
                .collect()
        }
    }))
}

fn array_text(items: &[String]) -> String {
    // As in an array of `regtype`, a name with a space or a quote is quoted.
    let items = items
        .iter()
        .map(|item| {
            if item.contains([' ', ',', '"', '\\', '{', '}']) {
                format!("\"{}\"", item.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                item.clone()
            }
        })
        .collect::<Vec<_>>();
    format!("{{{}}}", items.join(","))
}

pub(super) fn text(name: &str, value: &str) -> (ColumnName, Value) {
    (name.to_string().into(), Value::String(value.to_string()))
}

fn boolean(name: &str, value: bool) -> (ColumnName, Value) {
    (name.to_string().into(), Value::Bool(value))
}

fn timestamp(name: &str, micros: i64) -> (ColumnName, Value) {
    (
        name.to_string().into(),
        Value::Typed(TypedValue::TimestampTz(micros)),
    )
}

pub(in crate::catalog) fn optional_timestamp_value(
    name: &str,
    value: Option<i64>,
) -> (ColumnName, Value) {
    (
        name.to_string().into(),
        value.map_or(Value::Null, |micros| {
            let postgres_epoch_offset =
                crate::types::extended::temporal::calendar::UNIX_TO_POSTGRES_SECS
                    * crate::types::extended::temporal::calendar::USECS_PER_SEC;
            micros
                .checked_sub(postgres_epoch_offset)
                .map_or(Value::Null, |micros| {
                    Value::Typed(crate::types::typed::TypedValue::TimestampTz(micros))
                })
        }),
    )
}

/// Whether `session` may read a relation, for the `information_schema` filters.
/// With no session every relation is visible.
pub(in crate::catalog) fn session_readable<'a>(
    catalog: &'a Catalog,
    current_database: Option<&'a str>,
    session: Option<&'a CassieSession>,
) -> impl Fn(&str) -> bool + 'a {
    move |name| {
        session.is_none_or(|session| {
            crate::app::relation_readable(
                catalog,
                current_database.unwrap_or("postgres"),
                session,
                name,
            )
        })
    }
}
