//! Checked byte copying for scoped native BIT/VARBIT sort keys.
use super::error::SortKeyError;
use cassie_core::types::extended::ExtendedType;
use cassie_core::types::semantic::SemanticValue;
use cassie_core::types::typed::{TypedKey, TypedValue};
use cassie_core::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

/// Whether a value and its declared type select the native BIT key builder.
#[must_use]
pub fn eligible(value: &Value, data_type: Option<&DataType>) -> bool {
    matches!(
        value,
        Value::Typed(TypedValue::Bit(_) | TypedValue::VarBit(_))
    ) && matches!(
        data_type,
        Some(DataType::Extended(
            ExtendedType::Bit { .. } | ExtendedType::VarBit { .. }
        ))
    )
}

/// Builds the native BIT/VARBIT sort key, returning it with its retained bytes.
///
/// # Errors
/// Returns the query's interruption or budget error, or a [`SortKeyError`]
/// when the shape or the admitted directory is violated.
pub fn build<J, A, R>(
    value: &Value,
    controls: &QueryExecutionControls,
) -> Result<(SemanticValue<J, A, R>, usize), CassieError> {
    build_observing(value, controls, |_| {})
}

/// Builds the key like [`build`], reporting each copied 1024-byte chunk to `observe_chunk`.
///
/// # Errors
/// Returns the same errors as [`build`].
pub fn build_observing<J, A, R>(
    value: &Value,
    controls: &QueryExecutionControls,
    mut observe_chunk: impl FnMut(usize),
) -> Result<(SemanticValue<J, A, R>, usize), CassieError> {
    let Value::Typed(TypedValue::Bit(bit) | TypedValue::VarBit(bit)) = value else {
        return Err(SortKeyError::Execution("invalid controlled bit sort key shape".into()).into());
    };
    controls.check_interruption()?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(bit.bytes().len())
        .map_err(SortKeyError::Allocation)?;
    if bytes.capacity() > bit.bytes().len() {
        return Err(SortKeyError::ResourceLimit(
            "bit sort key exceeded its admitted directory".into(),
        )
        .into());
    }
    for (index, chunk) in bit.bytes().chunks(1024).enumerate() {
        controls.check_interruption()?;
        bytes.extend_from_slice(chunk);
        observe_chunk(index);
        controls.check_interruption()?;
    }
    controls.check_interruption()?;
    let retained = bytes.capacity();
    Ok((
        SemanticValue::Typed(TypedKey::Bits(bytes, bit.len())),
        retained,
    ))
}
