use cassie_core::request::accounted::retained;

use crate::CassieError;
use cassie_core::types::{DataType, Value};

/// Heap retained by cloning an owned SQL value, in addition to its inline slot.
#[doc(hidden)]
pub fn value_clone_bytes(value: &Value) -> Result<usize, CassieError> {
    retained::value_clone_bytes(value).map_err(Into::into)
}

/// Counts the heap bytes retained by cloning a SQL data type.
///
/// # Errors
/// Returns a resource accounting overflow.
pub fn data_type_clone_bytes(data_type: &DataType) -> Result<usize, CassieError> {
    retained::data_type_clone_bytes(data_type).map_err(Into::into)
}

/// Counts the existing JSON serializer output without constructing its output buffer.
#[doc(hidden)]
pub fn serialized_json_bytes(value: &serde_json::Value) -> Result<usize, CassieError> {
    retained::serialized_json_bytes(value).map_err(Into::into)
}

/// Counts lookup text storage by entry and name bytes.
///
/// # Errors
/// Returns a resource accounting overflow.
pub fn lookup_bytes(entries: usize, names_bytes: usize) -> Result<usize, CassieError> {
    retained::lookup_bytes(entries, names_bytes).map_err(Into::into)
}

/// Bounds the bucket directory for a retained hash table.
///
/// # Errors
/// Returns a resource-limit error when the directory size overflows.
#[doc(hidden)]
pub fn hash_table_bytes<T>(entries: usize) -> Result<usize, CassieError> {
    retained::hash_table_bytes::<T>(entries).map_err(Into::into)
}

/// Returns the next stable grown capacity for a collection.
///
/// # Errors
/// Returns a resource accounting overflow.
pub fn grown_capacity(count: usize, minimum: usize) -> Result<usize, CassieError> {
    retained::grown_capacity(count, minimum).map_err(Into::into)
}

#[doc(hidden)]
pub fn add(left: usize, right: usize) -> Result<usize, CassieError> {
    retained::add(left, right).map_err(Into::into)
}

#[doc(hidden)]
pub fn mul(left: usize, right: usize) -> Result<usize, CassieError> {
    retained::mul(left, right).map_err(Into::into)
}

/// A conservative, allocation-free bound for numeric text expansion. Input
/// grammar and range errors remain owned by `numeric::parse_text`. Decimal
/// exponents (including separators) can add digits before or after the point;
/// radix literals expand by at most four bits per source digit instead.
///
/// # Errors
/// Returns a resource-limit error if the size calculation overflows.
#[doc(hidden)]
pub fn numeric_input_bytes(text: &str) -> Result<usize, CassieError> {
    use cassie_core::types::extended::numeric;

    let body = text.trim().trim_start_matches(['+', '-']);
    let radix = body.get(..2).is_some_and(|prefix| {
        ["0x", "0o", "0b"]
            .iter()
            .any(|radix| prefix.eq_ignore_ascii_case(radix))
    });
    let exponent = if radix {
        0
    } else {
        body.rsplit_once(['e', 'E'])
            .and_then(|(_, raw)| {
                raw.trim_start_matches(['+', '-'])
                    .bytes()
                    .filter(|byte| *byte != b'_')
                    .try_fold(0usize, |value, byte| {
                        if !byte.is_ascii_digit() {
                            return None;
                        }
                        value.checked_mul(10)?.checked_add(usize::from(byte - b'0'))
                    })
            })
            .unwrap_or(0)
    };
    // Larger nonzero values fail the existing shape check before coefficient
    // construction. Zero coefficients need only their bounded display scale.
    let expansion = exponent.min(numeric::MAX_INTEGER_DIGITS + numeric::MAX_DSCALE as usize);
    add(mul(text.len(), 4)?, add(expansion, 16)?)
}

/// Upper bound for the document that decoding a SQL value gives, and for the text of one
/// that is already decoded.
///
/// # Errors
/// Returns a resource-limit error when the bound overflows.
pub fn decoded_document_bytes(value: &Value) -> Result<usize, CassieError> {
    match value {
        Value::String(text) => crate::accounted::json::decoded_text_bytes(text.as_bytes()),
        Value::Json(value) => add(
            crate::accounted::json::decoded_copy_bytes(value)?,
            // The text, and the buffer its longest string is read into.
            mul(serialized_json_bytes(value)?, 3)?,
        ),
        _ => crate::accounted::json::serialized_decode_bytes(16),
    }
}
