//! Database-scoped discovery of the table, view and sequence objects Cassie stores.
use super::VirtualRow;
use crate::catalog::{
    local_name, relation_belongs_to_database, relation_schema_name, Catalog, SequenceMeta,
};
use cassie_core::types::{ColumnName, DataType, Value};

#[must_use]
pub fn schema_factory(name: &str) -> Option<crate::virtual_views::SchemaFactory> {
    match name {
        "pg_catalog.pg_tables" => Some(|| {
            vec![
                name_type("schemaname"),
                name_type("tablename"),
                name_type("tableowner"),
                name_type("tablespace"),
                boolean("hasindexes"),
                boolean("hasrules"),
                boolean("hastriggers"),
                boolean("rowsecurity"),
            ]
        }),
        "pg_catalog.pg_views" => Some(|| {
            vec![
                name_type("schemaname"),
                name_type("viewname"),
                name_type("viewowner"),
                text("definition"),
            ]
        }),
        "pg_catalog.pg_matviews" => Some(|| {
            vec![
                text("schemaname"),
                text("matviewname"),
                text("matviewowner"),
                text("tablespace"),
                boolean("hasindexes"),
                boolean("ispopulated"),
                text("definition"),
            ]
        }),
        "pg_catalog.pg_sequences" => Some(|| {
            vec![
                text("schemaname"),
                text("sequencename"),
                text("sequenceowner"),
                text("data_type"),
                bigint("start_value"),
                bigint("min_value"),
                bigint("max_value"),
                bigint("increment_by"),
                boolean("cycle"),
                bigint("cache_size"),
                bigint("last_value"),
            ]
        }),
        "pg_catalog.pg_sequence" => Some(|| {
            vec![
                oid("seqrelid", cassie_core::types::ObjectIdKind::Oid),
                oid("seqtypid", cassie_core::types::ObjectIdKind::Oid),
                bigint("seqstart"),
                bigint("seqincrement"),
                bigint("seqmax"),
                bigint("seqmin"),
                bigint("seqcache"),
                boolean("seqcycle"),
            ]
        }),
        "pg_catalog.cassie_sequence_state" => Some(|| {
            vec![
                text("relation_name"),
                bigint("last_value"),
                bigint("log_cnt"),
                boolean("is_called"),
            ]
        }),
        _ => None,
    }
}

#[must_use]
pub fn rows(catalog: &Catalog, name: &str, database: Option<&str>) -> Option<Vec<VirtualRow>> {
    let mut rows = match name {
        "pg_catalog.pg_tables" => {
            catalog
                .list_table_collections_canonical()
                .into_iter()
                .filter(|table| visible(&table.name, database))
                .map(|table| {
                    vec![
                        string("schemaname", relation_schema_name(&table.name)),
                        string("tablename", local_name(&table.name)),
                        // Ownership is not recorded in the current metadata format.
                        null("tableowner"),
                        null("tablespace"),
                        flag(
                            "hasindexes",
                            catalog.has_relation_index_history(&table.name),
                        ),
                        flag("hasrules", false),
                        flag("hastriggers", false),
                        flag("rowsecurity", false),
                    ]
                })
                .collect::<Vec<_>>()
        }
        "pg_catalog.pg_views" => catalog
            .list_views()
            .into_iter()
            .filter(|view| visible(&view.name, database))
            .map(|view| {
                vec![
                    string("schemaname", relation_schema_name(&view.name)),
                    string("viewname", local_name(&view.name)),
                    null("viewowner"),
                    string("definition", view.query),
                ]
            })
            .collect(),
        "pg_catalog.pg_matviews" => materialized_view_rows(catalog, database),
        "pg_catalog.pg_sequences" => catalog
            .list_sequences()
            .into_iter()
            .filter(|sequence| visible(&sequence.name, database))
            .map(|sequence| sequence_row(&sequence))
            .collect(),
        "pg_catalog.pg_sequence" => catalog
            .list_sequences()
            .into_iter()
            .filter(|sequence| visible(&sequence.name, database))
            .map(|sequence| {
                vec![
                    number(
                        "seqrelid",
                        crate::object_identity::stored_relation_oid(catalog, &sequence.name)
                            .map_or(0, i64::from),
                    ),
                    number("seqtypid", sequence.data_type.type_oid()),
                    number("seqstart", sequence.start_value),
                    number("seqincrement", sequence.increment_by),
                    number("seqmax", sequence.max_value),
                    number("seqmin", sequence.min_value),
                    number("seqcache", sequence.cache),
                    flag("seqcycle", sequence.cycle),
                ]
            })
            .collect(),
        // What `SELECT ... FROM a_sequence` reads.
        "pg_catalog.cassie_sequence_state" => sequence_states(catalog, database),
        _ => return None,
    };
    rows.sort_by(|left, right| {
        left[0]
            .1
            .as_str()
            .cmp(&right[0].1.as_str())
            .then_with(|| left[1].1.as_str().cmp(&right[1].1.as_str()))
    });
    Some(rows)
}

/// Cassie stores every value that a sequence hands out, so it reserves none
/// ahead (`log_cnt`).
fn sequence_states(catalog: &Catalog, database: Option<&str>) -> Vec<VirtualRow> {
    catalog
        .list_sequences()
        .into_iter()
        .filter(|sequence| visible(&sequence.name, database))
        .map(|sequence| {
            vec![
                string("relation_name", sequence.name),
                number("last_value", sequence.current_value),
                number("log_cnt", 0),
                flag("is_called", sequence.is_called),
            ]
        })
        .collect()
}

fn materialized_view_rows(catalog: &Catalog, database: Option<&str>) -> Vec<VirtualRow> {
    catalog
        .list_projection_metadata()
        .into_iter()
        .filter(|projection| {
            projection.kind == crate::catalog::ProjectionKind::Materialized
                && projection
                    .materialized
                    .as_ref()
                    .is_some_and(crate::catalog::is_sql_materialized_view)
                && visible(&projection.collection, database)
        })
        .map(|projection| {
            vec![
                string("schemaname", relation_schema_name(&projection.collection)),
                string("matviewname", local_name(&projection.collection)),
                null("matviewowner"),
                null("tablespace"),
                flag(
                    "hasindexes",
                    catalog.has_relation_index_history(&projection.collection),
                ),
                flag("ispopulated", projection.active_version.is_some()),
                string(
                    "definition",
                    projection
                        .materialized
                        .as_ref()
                        .map_or_else(String::new, |materialized| materialized.query.clone()),
                ),
            ]
        })
        .collect()
}

fn sequence_row(sequence: &SequenceMeta) -> VirtualRow {
    vec![
        string("schemaname", relation_schema_name(&sequence.name)),
        string("sequencename", local_name(&sequence.name)),
        null("sequenceowner"),
        string(
            "data_type",
            match sequence.data_type {
                DataType::SmallInt => "smallint",
                DataType::Int => "integer",
                DataType::BigInt => "bigint",
                _ => "unknown",
            },
        ),
        number("start_value", sequence.start_value),
        number("min_value", sequence.min_value),
        number("max_value", sequence.max_value),
        number("increment_by", sequence.increment_by),
        flag("cycle", sequence.cycle),
        number("cache_size", sequence.cache),
        (
            "last_value".into(),
            if sequence.is_called {
                Value::Int64(sequence.current_value)
            } else {
                Value::Null
            },
        ),
    ]
}

fn visible(name: &str, database: Option<&str>) -> bool {
    database.is_none_or(|database| relation_belongs_to_database(name, database))
}
fn oid(name: &str, kind: cassie_core::types::ObjectIdKind) -> (String, DataType) {
    (name.to_owned(), DataType::ObjectId(kind))
}

fn text(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::Text)
}

fn name_type(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::Name)
}
fn bigint(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::BigInt)
}
fn boolean(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::Boolean)
}
fn string(name: &str, value: impl Into<String>) -> (ColumnName, Value) {
    (name.to_owned().into(), Value::String(value.into()))
}
fn null(name: &str) -> (ColumnName, Value) {
    (name.to_owned().into(), Value::Null)
}
fn flag(name: &str, value: bool) -> (ColumnName, Value) {
    (name.to_owned().into(), Value::Bool(value))
}
fn number(name: &str, value: i64) -> (ColumnName, Value) {
    (name.to_owned().into(), Value::Int64(value))
}
