//! Fixed-stack REAL output for admitted binary COPY fields.

use std::fmt;

use crate::types::{typed::TypedValue, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

struct Output {
    bytes: [u8; 128],
    len: usize,
}

impl Output {
    const fn new() -> Self {
        Self {
            bytes: [0; 128],
            len: 0,
        }
    }

    fn text(&self) -> Result<&str, fmt::Error> {
        std::str::from_utf8(&self.bytes[..self.len]).map_err(|_| fmt::Error)
    }
}

impl fmt::Write for Output {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len.checked_add(text.len()).ok_or(fmt::Error)?;
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

pub(super) fn decode(
    oid: i64,
    bytes: &[u8],
    column: usize,
    controls: &QueryExecutionControls,
) -> Result<Option<(String, QueryMemoryReservation)>, CassieError> {
    if oid != 700 {
        return Ok(None);
    }
    controls.check_interruption()?;
    let value = super::super::super::codecs::binary_to_value(bytes, oid).map_err(|error| {
        CassieError::Parse(format!(
            "COPY binary field {} is invalid: {error}",
            column + 1
        ))
    })?;
    controls.check_interruption()?;
    let Value::Typed(TypedValue::Real(value)) = value else {
        return Err(CassieError::Execution(
            "unexpected binary COPY real value".into(),
        ));
    };
    let mut output = Output::new();
    crate::types::extended::real::format_to(value, &mut output)
        .map_err(|_| CassieError::Execution("binary COPY real output exceeded stack".into()))?;
    let memory = controls.reserve_query_memory(output.len)?;
    let mut text = String::new();
    text.try_reserve_exact(output.len)
        .map_err(|error| cassie_runtime::memory::owned::allocation_error(&error))?;
    if text.capacity() > output.len {
        return Err(CassieError::ResourceLimit(
            "allocator exceeded admitted COPY real capacity".into(),
        ));
    }
    text.push_str(
        output
            .text()
            .map_err(|_| CassieError::Execution("invalid binary COPY real output".into()))?,
    );
    controls.check_interruption()?;
    Ok(Some((text, memory)))
}
