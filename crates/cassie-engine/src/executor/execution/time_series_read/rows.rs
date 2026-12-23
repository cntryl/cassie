//! Schema-aware row materialization for controlled time-series reads.
use super::{
    json_to_query_value, payload_field, BatchRow, CollectionSchema, DataType, DocumentRef, Value,
};
use crate::types::ColumnName;

/// The names and types every row of one read shares.
pub(super) struct RowNames {
    identity: ColumnName,
    fields: Vec<ColumnName>,
    types: Option<std::sync::Arc<Vec<DataType>>>,
}

impl RowNames {
    pub(super) fn new(fields: &[String], schema: Option<&CollectionSchema>) -> Self {
        let declares_id = schema.is_some_and(CollectionSchema::declares_id);
        let mut names = Self {
            identity: ColumnName::from(crate::types::row_identity::ROW_IDENTITY_COLUMN),
            fields: fields
                .iter()
                .filter(|field| {
                    !crate::types::row_identity::is_identity_reference(field, declares_id)
                })
                .map(|field| ColumnName::from(field.as_str()))
                .collect(),
            types: None,
        };
        let mut untyped = names.row("", std::iter::repeat(Value::Null));
        crate::executor::scan::attach_types([&mut untyped], schema);
        names.types = untyped.shared_data_types();
        names
    }

    fn row(&self, id: &str, values: impl Iterator<Item = Value>) -> BatchRow {
        let mut entries = Vec::with_capacity(self.fields.len() + 1);
        entries.push((self.identity.clone(), Value::String(id.to_owned())));
        entries.extend(self.fields.iter().cloned().zip(values));
        BatchRow::from_projected_values(entries).with_optional_data_types(self.types.clone())
    }
}

pub(super) fn document_to_row(
    document: &DocumentRef,
    names: &RowNames,
    schema: Option<&CollectionSchema>,
) -> BatchRow {
    let values = names.fields.iter().map(|field| {
        payload_field(&document.payload, field)
            .map_or(Value::Null, |value| typed_value(value, schema, field))
    });
    names.row(&document.id, values)
}

fn typed_value(value: &serde_json::Value, schema: Option<&CollectionSchema>, field: &str) -> Value {
    match schema
        .and_then(|schema| {
            schema.fields.iter().find(|entry| {
                crate::sql::ColumnIdentifierPath::matches_stored_field(field, &entry.name)
            })
        })
        .map(|entry| &entry.data_type)
    {
        Some(kind @ DataType::Array(_)) => crate::executor::scan::json_to_typed_value(value, kind),
        Some(DataType::Int | DataType::BigInt) => value
            .as_i64()
            .map_or_else(|| json_to_query_value(value), Value::Int64),
        Some(DataType::Float) => value
            .as_f64()
            .map_or_else(|| json_to_query_value(value), Value::Float64),
        Some(DataType::Boolean) => value
            .as_bool()
            .map_or_else(|| json_to_query_value(value), Value::Bool),
        Some(data_type @ (DataType::Date | DataType::Time | DataType::Timestamp)) => {
            crate::types::extended::temporal_column_value(value, data_type)
                .map_or_else(|| json_to_query_value(value), Value::Typed)
        }
        _ => json_to_query_value(value),
    }
}
