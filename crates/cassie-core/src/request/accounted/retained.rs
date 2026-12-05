use std::io::{self, Write};
use std::mem::size_of;

use super::{json, AccountingError};
use crate::types::{DataType, Value};

/// Heap retained by cloning an owned SQL value, in addition to its inline slot.
///
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
#[doc(hidden)]
pub fn value_clone_bytes(value: &Value) -> Result<usize, AccountingError> {
    match value {
        Value::String(text) => Ok(text.capacity()),
        Value::Vector(vector) => mul(vector.values.capacity(), size_of::<f32>()),
        Value::Array(array) => {
            let dimensions = mul(
                array.dimensions().len(),
                size_of::<crate::types::ArrayDimension>(),
            )?;
            let elements = mul(array.elements().len(), size_of::<Value>())?;
            array
                .elements()
                .iter()
                .try_fold(add(dimensions, elements)?, |bytes, element| {
                    add(bytes, value_clone_bytes(element)?)
                })
        }
        Value::Json(value) => Ok(json::retained_bytes(value)? - size_of::<serde_json::Value>()),
        Value::Null | Value::Bool(_) | Value::Int64(_) | Value::Float64(_) => Ok(0),
        Value::Typed(typed) => Ok(typed.heap_bytes()),
    }
}

/// ARRAY types own one boxed element type at each nesting level.
///
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
pub fn data_type_clone_bytes(data_type: &DataType) -> Result<usize, AccountingError> {
    match data_type {
        DataType::Array(element) => add(size_of::<DataType>(), data_type_clone_bytes(element)?),
        _ => Ok(0),
    }
}

/// Counts the exact existing JSON serializer output without constructing its output buffer.
///
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
#[doc(hidden)]
pub fn serialized_json_bytes<T: serde::Serialize + ?Sized>(
    value: &T,
) -> Result<usize, AccountingError> {
    let mut output = CountingWriter { bytes: 0 };
    serde_json::to_writer(&mut output, value).map_err(|_| AccountingError::StateSizeOverflow)?;
    Ok(output.bytes)
}

struct CountingWriter {
    bytes: usize,
}

impl Write for CountingWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes = self
            .bytes
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("serialized JSON length overflow"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

///
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
pub fn lookup_bytes(entries: usize, names_bytes: usize) -> Result<usize, AccountingError> {
    add(hash_table_bytes::<(String, usize)>(entries)?, names_bytes)
}

/// Buckets, control bytes and the aligned control/header tail of a retained hash table.
///
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
pub fn hash_table_bytes<T>(entries: usize) -> Result<usize, AccountingError> {
    if entries == 0 {
        return Ok(0);
    }
    let required = add(mul(entries, 8)?, 6)? / 7;
    let buckets = required
        .max(4)
        .checked_next_power_of_two()
        .ok_or(AccountingError::StateSizeOverflow)?;
    add(
        mul(buckets, add(size_of::<T>(), 1)?)?,
        16 * size_of::<usize>(),
    )
}

///
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
pub fn grown_capacity(count: usize, minimum: usize) -> Result<usize, AccountingError> {
    if count == 0 {
        return Ok(0);
    }
    count
        .max(minimum)
        .checked_next_power_of_two()
        .ok_or(AccountingError::StateSizeOverflow)
}

///
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
#[doc(hidden)]
pub fn add(left: usize, right: usize) -> Result<usize, AccountingError> {
    left.checked_add(right)
        .ok_or(AccountingError::StateSizeOverflow)
}

///
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
#[doc(hidden)]
pub fn mul(left: usize, right: usize) -> Result<usize, AccountingError> {
    left.checked_mul(right)
        .ok_or(AccountingError::StateSizeOverflow)
}
