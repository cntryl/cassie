#[cfg(test)]
#[path = "json/controlled_parse.rs"]
pub mod controlled_parse;
#[path = "json/tree_estimate.rs"]
pub mod tree_estimate;

use cassie_core::request::accounted::json;

use crate::CassieError;

pub use json::{retained_map_bytes, JSON_MAP_ENTRY_BYTES};

/// Estimates an already-owned JSON value, including unused String and Vec capacity.
///
/// # Errors
///
/// Returns a resource-limit error if the size estimate overflows.
#[doc(hidden)]
pub fn retained_bytes(value: &serde_json::Value) -> Result<usize, CassieError> {
    Ok(json::retained_bytes(value)?)
}

/// # Errors
///
/// Returns a resource-limit error if the size estimate overflows.
#[doc(hidden)]
pub fn serialized_decode_bytes(raw_bytes: usize) -> Result<usize, CassieError> {
    Ok(json::serialized_decode_bytes(raw_bytes)?)
}

/// Upper bound for decoding `text`, from the values and strings it holds.
///
/// # Errors
///
/// Returns a resource-limit error if the bound overflows.
#[doc(hidden)]
pub fn decoded_text_bytes(text: &[u8]) -> Result<usize, CassieError> {
    Ok(json::decoded_text_bytes(text)?)
}

/// Upper bound for a decoded copy of `value`.
///
/// # Errors
///
/// Returns a resource-limit error if the bound overflows.
#[doc(hidden)]
pub fn decoded_copy_bytes(value: &serde_json::Value) -> Result<usize, CassieError> {
    Ok(json::decoded_copy_bytes(value)?)
}
