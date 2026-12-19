//! Format a number token already accepted by the raw JSON scanner.
use crate::accounted::Accounted;
use crate::controls::QueryExecutionControls;
use crate::CassieError;

use super::forest::jsonb_number::{self, FormatError};

pub enum RawNumberError {
    Overflow,
    Control(CassieError),
}

pub fn format(
    token: &str,
    controls: &QueryExecutionControls,
) -> Result<Accounted<String>, RawNumberError> {
    let text =
        jsonb_number::format_number_with_observer(token, controls, |_| {}).map_err(|error| {
            match error {
                FormatError::Overflow => RawNumberError::Overflow,
                FormatError::Control(error) => RawNumberError::Control(error),
            }
        })?;
    let (text, memory) = text.into_parts();
    Ok(Accounted::from_admitted(text, memory))
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn format_observing(
    token: &str,
    controls: &QueryExecutionControls,
    mut observe: impl FnMut(),
) -> Result<Accounted<String>, RawNumberError> {
    let text = jsonb_number::format_number_with_observer(token, controls, |_| observe()).map_err(
        |error| match error {
            FormatError::Overflow => RawNumberError::Overflow,
            FormatError::Control(error) => RawNumberError::Control(error),
        },
    )?;
    let (text, memory) = text.into_parts();
    Ok(Accounted::from_admitted(text, memory))
}
