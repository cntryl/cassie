use crate::catalog::{
    local_name, relation_belongs_to_database, relation_schema_name, Catalog, SequenceMeta,
};
use cassie_core::types::{ColumnName, DataType, Value};

use super::VirtualRow;

#[must_use]
pub fn information_schema_sequences_schema() -> Vec<(String, DataType)> {
    vec![
        text("sequence_catalog"),
        text("sequence_schema"),
        text("sequence_name"),
        text("data_type"),
        int("numeric_precision"),
        int("numeric_precision_radix"),
        int("numeric_scale"),
        text("start_value"),
        text("minimum_value"),
        text("maximum_value"),
        text("increment"),
        text("cycle_option"),
    ]
}

#[must_use]
pub fn information_schema_sequences(
    catalog: &Catalog,
    current_database: Option<&str>,
) -> Vec<VirtualRow> {
    catalog
        .list_sequences()
        .into_iter()
        .filter(|sequence| {
            current_database
                .is_none_or(|database| relation_belongs_to_database(&sequence.name, database))
        })
        .map(|sequence| sequence_row(&sequence))
        .collect()
}

/// Blanks the `last_value` column of `pg_catalog.pg_sequences` rows.
#[must_use]
pub fn hide_last_value(mut rows: Vec<VirtualRow>) -> Vec<VirtualRow> {
    for (name, value) in rows.iter_mut().flatten() {
        if name == "last_value" {
            *value = Value::Null;
        }
    }
    rows
}

fn sequence_row(sequence: &SequenceMeta) -> VirtualRow {
    vec![
        string(
            "sequence_catalog",
            crate::catalog::relation_database_name(&sequence.name)
                .unwrap_or_else(|| "cassie".to_string()),
        ),
        string("sequence_schema", relation_schema_name(&sequence.name)),
        string("sequence_name", local_name(&sequence.name)),
        string("data_type", sequence_data_type(&sequence.data_type)),
        int_value("numeric_precision", numeric_precision(&sequence.data_type)),
        int_value("numeric_precision_radix", 2),
        int_value("numeric_scale", 0),
        string("start_value", sequence.start_value.to_string()),
        string("minimum_value", sequence.min_value.to_string()),
        string("maximum_value", sequence.max_value.to_string()),
        string("increment", sequence.increment_by.to_string()),
        string("cycle_option", if sequence.cycle { "YES" } else { "NO" }),
    ]
}

fn sequence_data_type(data_type: &DataType) -> String {
    match data_type {
        DataType::SmallInt => "smallint".to_string(),
        DataType::Int => "integer".to_string(),
        DataType::BigInt => "bigint".to_string(),
        _ => data_type.type_name(),
    }
}

fn numeric_precision(data_type: &DataType) -> i64 {
    match data_type {
        DataType::SmallInt => 16,
        DataType::Int => 32,
        _ => 64,
    }
}

fn text(name: &str) -> (String, DataType) {
    (name.to_string(), DataType::Text)
}

fn int(name: &str) -> (String, DataType) {
    (name.to_string(), DataType::Int)
}

fn string(name: &str, value: impl Into<String>) -> (ColumnName, Value) {
    (name.to_string().into(), Value::String(value.into()))
}

fn int_value(name: &str, value: i64) -> (ColumnName, Value) {
    (name.to_string().into(), Value::Int64(value))
}
