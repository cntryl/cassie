//! Whole rows a point read decoded under the lane proof, built without the
//! JSON document the ordinary read would produce.
//!
//! A proven row names exactly the stored fields, each with the value the
//! document would hold. When those fields are exactly the catalog schema's
//! plain-typed fields, [`own_proven_document`] reserves, converts and returns
//! what [`super::own_document`] would for that document.
use crate::executor::batch::BatchRow;
use crate::executor::QueryError;
use crate::types::{DataType, Value};
use cassie_catalog::CollectionSchema;
use cassie_executor::typed_read_policy::{direct_proven_value, ProvenLayout, ProvenValue};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_storage::adapter::ProvenValue as StorageProvenValue;

use super::accounting::add;
use super::{check_controls, RowTemplate};

/// What [`super::own_document`] returns for the document `{names: values}`.
/// `rows` must be the whole-row template of `schema`.
///
/// # Errors
/// Returns the same interruption and resource-limit errors at the same points.
pub(crate) fn own_proven_document(
    id: &str,
    values: Vec<StorageProvenValue>,
    layout: &ProvenLayout,
    (schema, rows): (&CollectionSchema, &RowTemplate),
    controls: &QueryExecutionControls,
) -> Result<(QueryMemoryReservation, BatchRow), QueryError> {
    check_controls(controls)?;
    let heap = values
        .iter()
        .try_fold(0, |bytes, value| add(bytes, heap(value)))?;
    let memory = controls.reserve_query_memory(rows.declared_row_bytes(id, heap)?)?;
    check_controls(controls)?;
    let mut values = values.into_iter().map(Some).collect::<Vec<_>>();
    let typed = schema.fields.iter().enumerate().map(|(index, field)| {
        let value = values[layout.lane(index)]
            .take()
            .unwrap_or(StorageProvenValue::Null);
        typed(value, &field.data_type)
    });
    let row = super::super::hydrate_character_arrays(rows.declared_row(id, typed), controls)?;
    check_controls(controls)?;
    Ok((memory, row))
}

/// The heap bytes `value_heap` counts for the document value of a plain field.
fn heap(value: &StorageProvenValue) -> usize {
    match value {
        StorageProvenValue::Text(text) => text.len(),
        StorageProvenValue::Null
        | StorageProvenValue::Integer(_)
        | StorageProvenValue::Boolean(_) => 0,
    }
}

/// `json_to_typed_value` of the document value, without building it where the
/// conversion is the identity on the carrier.
fn typed(value: StorageProvenValue, data_type: &DataType) -> Value {
    let value = match value {
        StorageProvenValue::Null => ProvenValue::Null,
        StorageProvenValue::Integer(value) => ProvenValue::Integer(value),
        StorageProvenValue::Boolean(value) => ProvenValue::Boolean(value),
        StorageProvenValue::Text(value) => ProvenValue::Text(value),
    };
    match direct_proven_value(value, data_type) {
        Ok(value) => value,
        Err(value) => super::super::json_to_typed_value(&document_value(value), data_type),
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
