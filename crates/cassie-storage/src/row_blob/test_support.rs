//! Shared fixtures for the row-blob codec unit tests.

use std::collections::HashSet;

use super::{decode, RowBlobDecodeError, RowSchema};
use crate::StorageCodecError;

/// Parses a JSON field payload the way the storage row decoder expects.
pub(crate) fn decode_json(bytes: &[u8]) -> Result<serde_json::Value, StorageCodecError> {
    match cassie_runtime::accounted::json_arena::parse_value_with_optional_controls(bytes, None) {
        Ok(parsed) => Ok(parsed.get().clone()),
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error)) => {
            Err(StorageCodecError::InvalidEncoding(error.to_string()))
        }
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Invalid) => {
            Err(StorageCodecError::InvalidEncoding(
                cassie_runtime::accounted::json_arena::syntax_error(bytes),
            ))
        }
    }
}

pub(crate) fn decode_row(
    schema: &RowSchema,
    row: &[u8],
) -> Result<serde_json::Value, RowBlobDecodeError<StorageCodecError>> {
    decode::decode_row(schema, row, decode_json)
}

pub(crate) fn decode_projected_row(
    schema: &RowSchema,
    row: &[u8],
    projection: &HashSet<String>,
) -> Result<serde_json::Value, RowBlobDecodeError<StorageCodecError>> {
    decode::decode_projected_row(schema, row, projection, decode_json)
}

pub(crate) fn decode_projected_row_matching(
    schema: &RowSchema,
    row: &[u8],
    projection: &HashSet<String>,
    filter_field: &str,
    filter_value: &serde_json::Value,
) -> Result<Option<serde_json::Value>, RowBlobDecodeError<StorageCodecError>> {
    decode::decode_projected_row_matching(
        schema,
        row,
        projection,
        filter_field,
        filter_value,
        false,
        decode_json,
    )
}

/// Decodes a composite payload that is framed by its length prefix, matching
/// the field layout used inside a row blob.
pub(crate) fn decode_framed_composite(
    payload: &[u8],
) -> Result<serde_json::Value, RowBlobDecodeError<StorageCodecError>> {
    let mut frame = Vec::new();
    decode::write_varint(u64::try_from(payload.len()).unwrap_or(u64::MAX), &mut frame);
    frame.extend_from_slice(payload);
    decode::decode_composite(&mut super::Cursor::new(&frame), &decode_json, 0)
}

/// Decodes an enum payload that is framed by its length prefix.
pub(crate) fn decode_framed_enum(
    payload: &[u8],
) -> Result<serde_json::Value, RowBlobDecodeError<StorageCodecError>> {
    let mut frame = Vec::new();
    decode::write_varint(u64::try_from(payload.len()).unwrap_or(u64::MAX), &mut frame);
    frame.extend_from_slice(payload);
    decode::decode_enum(&mut super::Cursor::new(&frame))
}

/// Renders a row decode failure the way its variant reports it.
pub(crate) fn error_text<E: std::fmt::Display>(error: &RowBlobDecodeError<E>) -> String {
    match error {
        RowBlobDecodeError::Codec(error) => error.to_string(),
        RowBlobDecodeError::Json(error) => error.to_string(),
        RowBlobDecodeError::DataCorruption { message, .. } => message.clone(),
    }
}

/// Returns the SQLSTATE recorded for a data-corruption failure.
pub(crate) fn corruption_sql_state<E>(error: &RowBlobDecodeError<E>) -> &'static str {
    match error {
        RowBlobDecodeError::DataCorruption { sqlstate, .. } => sqlstate,
        RowBlobDecodeError::Codec(_) | RowBlobDecodeError::Json(_) => "",
    }
}
