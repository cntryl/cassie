//! Decode one reached raw JSON string while retaining its admitted owner.
use std::fmt;

use crate::accounted::Accounted;
use crate::controls::QueryExecutionControls;
use crate::CassieError;

use super::cursor::{Cursor, CursorError, Position};

#[cfg(test)]
#[path = "raw_decode_tests.rs"]
mod tests;

#[derive(Debug)]
pub struct DecodeError(CursorError);

#[derive(Clone, Copy)]
pub struct RawPosition {
    pub offset: usize,
    pub line: usize,
    pub column: usize,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            CursorError::Syntax(error) => error.write_message(out),
            CursorError::Interrupted(error) => write!(out, "{error}"),
            _ => out.write_str("invalid JSON string"),
        }
    }
}

impl DecodeError {
    pub fn into_control(self) -> Result<CassieError, Self> {
        match self.0 {
            CursorError::Interrupted(error) => Ok(error),
            other => Err(Self(other)),
        }
    }
}

pub fn decode(
    raw: &str,
    controls: &QueryExecutionControls,
) -> Result<Accounted<String>, DecodeError> {
    decode_at(
        raw,
        RawPosition {
            offset: 0,
            line: 1,
            column: 0,
        },
        controls,
    )
}

pub fn decode_at(
    source: &str,
    position: RawPosition,
    controls: &QueryExecutionControls,
) -> Result<Accounted<String>, DecodeError> {
    // The caller supplies a position reached by the checked raw scanner; the
    // character-boundary check also prevents creating a cursor inside UTF-8.
    if !source.is_char_boundary(position.offset) {
        return Err(DecodeError(CursorError::Interrupted(
            CassieError::Execution("invalid JSON key position".into()),
        )));
    }
    let mut cursor = Cursor::restore_validated(
        source.as_bytes(),
        Position {
            offset: position.offset,
            line: position.line,
            column: position.column,
        },
        controls,
    );
    let value = cursor.read_string().map_err(DecodeError)?;
    let (text, memory) = value.into_parts();
    Ok(Accounted::from_admitted(text, memory))
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn decode_observing(
    raw: &str,
    controls: &QueryExecutionControls,
    observer: impl FnMut(),
) -> Result<Accounted<String>, DecodeError> {
    let mut cursor = Cursor::from_str(raw, controls);
    let value = cursor.read_string_observed(observer).map_err(DecodeError)?;
    let (text, memory) = value.into_parts();
    Ok(Accounted::from_admitted(text, memory))
}
