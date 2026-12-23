use std::mem::size_of;

use super::{check_controls, InputBatch, Request};
use crate::executor::batch::{Batch, BatchRow};
use crate::executor::QueryError;
use crate::types::{ArrayDimension, DataType, SqlArray, Value};
use cassie_catalog::CollectionSchema;
use cassie_runtime::accounted::json;
use cassie_runtime::CassieError;

pub(crate) fn identifier_scratch_bytes(
    longest: usize,
    schema: Option<&CollectionSchema>,
) -> Result<usize, CassieError> {
    if longest == 0 {
        return Ok(0);
    }
    let catalog_name = schema.map_or(0, |schema| {
        schema
            .fields
            .iter()
            .map(|field| field.name.len())
            .max()
            .unwrap_or(0)
    });
    // At most four parsed components, temporary lookup candidates, escaped canonical names,
    // and one matching catalog component coexist. This allowance is reused per worker.
    add(512, add(mul(longest, 32)?, mul(catalog_name, 8)?)?)
}

pub(super) fn conversion_bytes(
    inputs: &[InputBatch],
    request: &Request<'_>,
    workers: usize,
) -> Result<usize, QueryError> {
    let mut bytes = mul(inputs.len(), size_of::<Batch>())?;
    if workers > 1 {
        // Partition slots, retained worker results, joined results, final batch slots, and
        // scoped handle/header buffers. All vectors use their known exact upper lengths.
        bytes = add(bytes, mul(inputs.len(), size_of::<(usize, InputBatch)>())?)?;
        bytes = add(bytes, mul(inputs.len(), 2 * size_of::<(usize, Batch)>())?)?;
        bytes = add(bytes, mul(workers, 3 * size_of::<Vec<usize>>() + 64)?)?;
    }
    for input in inputs {
        for index in 0..input.len() {
            check_controls(request.controls)?;
            let document = input.document(index);
            bytes = add(bytes, request.rows.document_bytes(document)?)?;
        }
    }
    Ok(bytes)
}

/// What `batches` hold, by the same rules [`conversion_bytes`] admits them with.
pub(super) fn converted_bytes(batches: &[Batch]) -> Result<usize, CassieError> {
    batches
        .iter()
        .try_fold(mul(batches.len(), size_of::<Batch>())?, |bytes, batch| {
            let slots = mul(batch.capacity(), size_of::<BatchRow>())?;
            batch.iter().try_fold(add(bytes, slots)?, |bytes, row| {
                add(bytes, row.unleased_body_bytes()?)
            })
        })
}

pub(in crate::executor::scan) fn value_heap(
    value: &serde_json::Value,
    data_type: Option<&DataType>,
) -> Result<usize, CassieError> {
    if let Some(DataType::Vector(expected_dimensions)) = data_type {
        if value.as_array().is_some_and(|values| {
            (1..=16_000).contains(&values.len())
                && expected_dimensions.is_none_or(|dimensions| values.len() == dimensions)
        }) {
            let dimensions = value.as_array().map_or(0, Vec::len);
            let float_bytes = mul(grown_capacity(dimensions, 4)?, size_of::<f32>())?;
            // Failed element parsing falls back to a complete JSON clone after the partial
            // float buffer is dropped; the numeric formatting scratch is transient.
            // Finite binary64 fixed decimal text fits within 350 bytes, including sign,
            // exponent-range zero padding and seventeen significant digits. String growth
            // can retain nearly twice that length; charge its buffer separately from values.
            return add(float_bytes.max(json::retained_bytes(value)?), 1_024);
        }
    }
    if data_type == Some(&DataType::Jsonb)
        || (matches!(data_type, Some(DataType::Json)) && (value.is_null() || value.is_string()))
    {
        return json::retained_bytes(value);
    }
    if let Some(array) = data_type.filter(|data_type| matches!(data_type, DataType::Array(_))) {
        if crate::executor::scan::composite_array_descriptor(array).is_none() {
            if let Some((dimensions, elements)) = SqlArray::storage_parts(value) {
                return stored_array_heap(dimensions, elements);
            }
        }
    }
    match value {
        serde_json::Value::String(value) => Ok(value.len()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => json::retained_bytes(value),
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            Ok(0)
        }
    }
}

/// What an array decoded from its storage envelope owns.
fn stored_array_heap(
    dimensions: usize,
    elements: &[serde_json::Value],
) -> Result<usize, CassieError> {
    let slots = add(
        mul(dimensions, size_of::<ArrayDimension>())?,
        mul(grown_capacity(elements.len(), 4)?, size_of::<Value>())?,
    )?;
    elements.iter().try_fold(slots, |bytes, element| {
        // A scalar element is stored under the name of its variant.
        let scalar = element
            .as_object()
            .filter(|object| object.len() == 1)
            .and_then(|object| object.values().next())
            .unwrap_or(element);
        let heap = match scalar {
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
                0
            }
            serde_json::Value::String(text) => text.len(),
            _ => json::retained_bytes(element)?,
        };
        add(bytes, heap)
    })
}

pub(in crate::executor::scan) fn has_semantic_metadata(schema: Option<&CollectionSchema>) -> bool {
    schema.is_some_and(|schema| {
        schema.fields.iter().any(|field| {
            matches!(
                field.data_type,
                DataType::Array(_) | DataType::Jsonb | DataType::Char { .. }
            )
        })
    })
}

pub(in crate::executor::scan) fn hash_table_bytes<T>(entries: usize) -> Result<usize, CassieError> {
    if entries == 0 {
        return Ok(0);
    }
    let required = add(mul(entries, 8)?, 6)? / 7;
    let buckets = required
        .max(4)
        .checked_next_power_of_two()
        .ok_or_else(overflow)?;
    add(mul(buckets, size_of::<T>() + 1)?, 16 * size_of::<usize>())
}

fn grown_capacity(count: usize, minimum: usize) -> Result<usize, CassieError> {
    if count == 0 {
        return Ok(0);
    }
    count
        .max(minimum)
        .checked_next_power_of_two()
        .ok_or_else(overflow)
}

pub(in crate::executor::scan) fn add(left: usize, right: usize) -> Result<usize, CassieError> {
    left.checked_add(right).ok_or_else(overflow)
}

pub(in crate::executor::scan) fn mul(left: usize, right: usize) -> Result<usize, CassieError> {
    left.checked_mul(right).ok_or_else(overflow)
}

fn overflow() -> CassieError {
    CassieError::ResourceLimit("scan row conversion accounting overflow".to_owned())
}
