//! Whole rows a point read decoded under the lane proof, built without the
//! JSON document the ordinary read would produce.
//!
//! A proven row names exactly the stored fields, each with the value the
//! document would hold. When those fields are exactly the catalog schema's
//! plain-typed fields, [`own_proven_document`] reserves, converts and returns
//! what [`super::own_full_document`] would for that document.
use crate::executor::batch::BatchRow;
use crate::executor::QueryError;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use crate::types::row_identity::is_row_identity_column;
use crate::types::{DataType, Value};
use cassie_catalog::CollectionSchema;
use cassie_storage::adapter::ProvenValue;

use super::accounting::{proven_full_row_bytes, proven_identifier_scratch};
use super::check_controls;

/// For each catalog field, in schema order, the stored lane holding it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ProvenLayout {
    lanes: Vec<usize>,
}

impl ProvenLayout {
    /// The stored lane for a field bound by exact name in this catalog schema.
    pub(crate) fn lane(&self, field: usize) -> usize {
        self.lanes[field]
    }

    /// The layout when the stored `names` are exactly the schema's fields and
    /// every field has a plain type whose document value converts directly.
    pub(crate) fn resolve(names: &[String], schema: &CollectionSchema) -> Option<Self> {
        if names.len() != schema.fields.len() {
            return None;
        }
        let lanes = schema
            .fields
            .iter()
            .map(|field| {
                if is_row_identity_column(&field.name) || !plain(&field.data_type) {
                    return None;
                }
                names.iter().position(|name| *name == field.name)
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { lanes })
    }
}

fn plain(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Boolean
            | DataType::Text
            | DataType::Date
    )
}

/// What [`super::own_full_document`] returns for the document `{names: values}`.
///
/// # Errors
/// Returns the same interruption and resource-limit errors at the same points.
pub(crate) fn own_proven_document(
    id: &str,
    values: Vec<ProvenValue>,
    layout: &ProvenLayout,
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<(QueryMemoryReservation, BatchRow), QueryError> {
    check_controls(controls)?;
    let names = || schema.fields.iter().map(|field| field.name.as_str());
    let mut memory = controls.reserve_query_memory(proven_identifier_scratch(names(), schema)?)?;
    let heaps = schema
        .fields
        .iter()
        .zip(&layout.lanes)
        .map(|(field, lane)| (field.name.as_str(), heap(&values[*lane])));
    memory.try_grow(proven_full_row_bytes(id, heaps, schema)?)?;
    check_controls(controls)?;
    let mut values = values.into_iter().map(Some).collect::<Vec<_>>();
    let mut row = Vec::new();
    super::super::push_row_identity(&mut row, id);
    for (field, lane) in schema.fields.iter().zip(&layout.lanes) {
        let value = values[*lane].take().unwrap_or(ProvenValue::Null);
        row.push((field.name.clone(), typed(value, &field.data_type)));
    }
    let row = super::super::typed_row(BatchRow::new(row), Some(schema));
    let row = super::super::hydrate_character_arrays(row, controls)?;
    check_controls(controls)?;
    Ok((memory, row))
}

/// The heap bytes `value_heap` counts for the document value of a plain field.
fn heap(value: &ProvenValue) -> usize {
    match value {
        ProvenValue::Text(text) => text.len(),
        ProvenValue::Null | ProvenValue::Integer(_) | ProvenValue::Boolean(_) => 0,
    }
}

/// `json_to_typed_value` of the document value, without building it where the
/// conversion is the identity on the carrier.
fn typed(value: ProvenValue, data_type: &DataType) -> Value {
    match (value, data_type) {
        (ProvenValue::Null, _) => Value::Null,
        (ProvenValue::Integer(value), DataType::SmallInt | DataType::Int | DataType::BigInt) => {
            Value::Int64(value)
        }
        (ProvenValue::Boolean(value), DataType::Boolean) => Value::Bool(value),
        (ProvenValue::Text(value), DataType::Text) => Value::String(value),
        (value, data_type) => super::super::json_to_typed_value(&document_value(value), data_type),
    }
}

fn document_value(value: ProvenValue) -> serde_json::Value {
    match value {
        ProvenValue::Null => serde_json::Value::Null,
        ProvenValue::Integer(value) => serde_json::Value::from(value),
        ProvenValue::Boolean(value) => serde_json::Value::Bool(value),
        ProvenValue::Text(value) => serde_json::Value::String(value),
    }
}

#[cfg(test)]
#[path = "proven_tests.rs"]
mod tests;
