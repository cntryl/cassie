//! Ordinary JSON parsing into the existing public `serde_json::Value` carrier.
use crate::accounted::Accounted;
use crate::controls::QueryExecutionControls;
use crate::CassieError;

use super::cursor::CursorError;
use super::document::{Document, DocumentError, ObjectPolicy, WrappedCause};
use super::sources::SourceStack;

#[cfg(test)]
#[path = "value/tests.rs"]
mod tests;

/// The longest document that is parsed without a check for interruption.
const SMALL_DOCUMENT_BYTES: usize = 1024;
const RESERVED_KEY_PREFIX: &[u8] = b"$serde_json";

#[doc(hidden)]
#[derive(Debug)]
pub enum ValueParseError {
    Invalid,
    Controlled(CassieError),
}

#[doc(hidden)]
pub fn parse_value(
    input: &[u8],
    controls: &QueryExecutionControls,
) -> Result<Accounted<serde_json::Value>, ValueParseError> {
    controls
        .check_interruption()
        .map_err(ValueParseError::Controlled)?;
    let retained_bytes =
        super::super::json::decoded_text_bytes(input).map_err(ValueParseError::Controlled)?;
    if let Some(parsed) = parse_small(input, retained_bytes, controls) {
        return Ok(parsed);
    }
    let reservation = controls
        .reserve_query_memory(retained_bytes)
        .map_err(ValueParseError::Controlled)?;
    let value = parse_value_in_reserved_memory(input, controls)?;
    Ok(Accounted::from_admitted(value, reservation))
}

/// Parses a small document under one lease. The arena charges each of its
/// buffers, which costs more than the parse of a document this size.
///
/// `None` leaves the document to the arena: it is large, invalid or deeply
/// nested, the lease was refused, or it may hold a key that `serde_json`
/// reserves for its own carriers.
fn parse_small(
    input: &[u8],
    retained_bytes: usize,
    controls: &QueryExecutionControls,
) -> Option<Accounted<serde_json::Value>> {
    if input.len() > SMALL_DOCUMENT_BYTES || may_hold_reserved_key(input) {
        return None;
    }
    // The parser collects the text of a string or number in a buffer that
    // doubles, and holds the old and the new one while it grows.
    let scratch_bytes = input.len().checked_mul(4)?;
    let mut reservation = controls
        .reserve_query_memory(retained_bytes.checked_add(scratch_bytes)?)
        .ok()?;
    let value = serde_json::from_slice(input).ok()?;
    reservation.shrink_to(retained_bytes);
    Some(Accounted::from_admitted(value, reservation))
}

fn may_hold_reserved_key(input: &[u8]) -> bool {
    // An escape of a code point can spell any part of the key.
    input.windows(2).any(|pair| pair == br"\u")
        || input
            .windows(RESERVED_KEY_PREFIX.len())
            .any(|part| part == RESERVED_KEY_PREFIX)
}

#[doc(hidden)]
pub fn parse_value_in_reserved_memory(
    input: &[u8],
    controls: &QueryExecutionControls,
) -> Result<serde_json::Value, ValueParseError> {
    controls
        .check_interruption()
        .map_err(ValueParseError::Controlled)?;
    let sources = SourceStack::from_bytes(input, controls).map_err(map_source_error)?;
    let value = super::stored_work::within(|| {
        let parsed =
            Document::parse_sources_with_policy(sources, controls, ObjectPolicy::Plain, |_| {})
                .map_err(map_document_error)?;
        parsed
            .forest
            .to_serde_value(parsed.root)
            .map_err(ValueParseError::Controlled)
    })?;
    controls
        .check_interruption()
        .map_err(ValueParseError::Controlled)?;
    Ok(value)
}

#[doc(hidden)]
pub fn parse_value_with_optional_controls(
    input: &[u8],
    controls: Option<&QueryExecutionControls>,
) -> Result<Accounted<serde_json::Value>, ValueParseError> {
    if let Some(controls) = controls {
        return parse_value(input, controls);
    }
    let limits = crate::controls::ExecutionSettings::default();
    let controls = QueryExecutionControls::from_limits(limits, std::time::Instant::now());
    parse_value(input, &controls)
}

#[doc(hidden)]
#[must_use]
pub fn syntax_error(input: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(input)
        .err()
        .map_or_else(
            || "invalid ordinary JSON".to_string(),
            |error| error.to_string(),
        )
}

fn map_source_error(error: CursorError) -> ValueParseError {
    match error {
        CursorError::Interrupted(error) => ValueParseError::Controlled(error),
        _ => ValueParseError::Invalid,
    }
}

fn map_document_error(error: DocumentError) -> ValueParseError {
    match error {
        DocumentError::Control(error)
        | DocumentError::Token(CursorError::Interrupted(error))
        | DocumentError::Wrapped(WrappedCause::Token(CursorError::Interrupted(error))) => {
            ValueParseError::Controlled(error)
        }
        _ => ValueParseError::Invalid,
    }
}
