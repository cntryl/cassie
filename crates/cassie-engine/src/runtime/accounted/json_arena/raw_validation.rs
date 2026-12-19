//! Validate a single decoded `RawValue` carrier before interpreting its contents.
use std::fmt;
use std::iter;

use serde::de::value::{BorrowedStrDeserializer, MapDeserializer};
use serde::Deserialize;
use serde_json::value::RawValue;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

use super::{DocumentError, Position};

pub(super) const RAW_VALUE_FIELD: &str = "$serde_json::private::RawValue";

pub(super) fn validate(
    source: &str,
    outer_position: Position,
    controls: &QueryExecutionControls,
) -> Result<(), DocumentError> {
    let mut openings = 0;
    for chunk in source.as_bytes().chunks(1024) {
        controls.check_interruption()?;
        openings += chunk
            .iter()
            .copied()
            .filter(|&byte| matches!(byte, b'[' | b'{'))
            .count();
    }

    // The dependency's iterative validator retains one byte per enclosing
    // container. Allow Vec growth overlap and its fixed error formatting.
    let scratch = openings
        .checked_mul(4)
        .and_then(|bytes| bytes.checked_add(1024))
        .ok_or_else(|| {
            CassieError::ResourceLimit("RawValue validation size overflow".to_string())
        })?;
    let _scratch = controls.reserve_query_memory(scratch)?;
    // Deserializing a borrowed RawValue from its string carrier invokes the
    // hardened raw validator without allocating a copy or interpreting a Value.
    let carrier = BorrowedStrDeserializer::<serde_json::Error>::new(source);
    let raw =
        <&RawValue>::deserialize(MapDeserializer::new(iter::once((RAW_VALUE_FIELD, carrier))));
    controls.check_interruption()?;
    if let Err(error) = raw {
        return Err(DocumentError::RawValidation(RawValidationDiagnostic::new(
            &error,
            outer_position,
        )?));
    }
    Ok(())
}

#[derive(Debug)]
pub(in crate::runtime::accounted::json_arena) struct RawValidationDiagnostic {
    message: [u8; 64],
    length: u8,
    pub(super) position: Position,
}

impl RawValidationDiagnostic {
    fn new(error: &serde_json::Error, outer_position: Position) -> Result<Self, CassieError> {
        let text = error.to_string();
        let (message, position) = if error.line() == 0 {
            (text.as_str(), outer_position)
        } else {
            let message = text
                .rsplit_once(" at line ")
                .map_or(text.as_str(), |(message, _)| message);
            (
                message,
                Position {
                    offset: 0,
                    line: error.line(),
                    column: error.column(),
                },
            )
        };
        // serde_json's raw structural errors contain fixed diagnostic text.
        // Keep the error inline so the validator's scratch lease can retire.
        let mut bytes = [0; 64];
        bytes
            .get_mut(..message.len())
            .ok_or_else(diagnostic_overflow)?
            .copy_from_slice(message.as_bytes());
        Ok(Self {
            message: bytes,
            length: u8::try_from(message.len()).map_err(|_| diagnostic_overflow())?,
            position,
        })
    }
}

impl fmt::Display for RawValidationDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = std::str::from_utf8(&self.message[..usize::from(self.length)])
            .map_err(|_| fmt::Error)?;
        write!(
            formatter,
            "{message} at line {} column {}",
            self.position.line, self.position.column
        )
    }
}

fn diagnostic_overflow() -> CassieError {
    CassieError::ResourceLimit("RawValue diagnostic exceeds its reserved size".to_string())
}
