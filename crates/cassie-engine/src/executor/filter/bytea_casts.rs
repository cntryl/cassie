//! Source-width-aware PostgreSQL integer/BYTEA casts.
use super::{QueryError, ScalarValue};
use crate::types::{DataType, IntegerByteaError, IntegerWidth};

/// Concatenate canonical hex carriers after binding selected the BYTEA overload.
pub(super) fn concatenate(
    left: &ScalarValue,
    right: &ScalarValue,
) -> Result<ScalarValue, QueryError> {
    if matches!(left, ScalarValue::Null) || matches!(right, ScalarValue::Null) {
        return Ok(ScalarValue::Null);
    }
    let (ScalarValue::Str(left), ScalarValue::Str(right)) = (left, right) else {
        return Err(invalid_bytea());
    };
    let left = canonical_digits(left)?;
    let right = canonical_digits(right)?;
    let capacity = left
        .len()
        .checked_add(right.len())
        .and_then(|length| length.checked_add(2))
        .ok_or_else(|| {
            QueryError::Cassie(cassie_runtime::CassieError::ResourceLimit(
                "BYTEA concatenation exceeds addressable memory".into(),
            ))
        })?;
    let mut output = String::with_capacity(capacity);
    output.push_str("\\x");
    output.push_str(left);
    output.push_str(right);
    Ok(ScalarValue::Str(output))
}

fn canonical_digits(value: &str) -> Result<&str, QueryError> {
    crate::types::bytea_input::validate(value).map_err(|error| QueryError::Cassie(error.into()))?;
    value.strip_prefix("\\x").ok_or_else(invalid_bytea)
}

/// The sixteen bytes of a UUID.
pub(super) fn from_uuid(value: &ScalarValue) -> Result<ScalarValue, QueryError> {
    let ScalarValue::Str(text) = value else {
        return Ok(ScalarValue::Null);
    };
    let uuid = crate::types::uuid_text::parse(text).ok_or_else(invalid_bytea)?;
    Ok(ScalarValue::Str(format!("\\x{}", uuid.simple())))
}

/// A UUID from exactly sixteen bytes.
pub(super) fn to_uuid(value: &ScalarValue) -> Result<ScalarValue, QueryError> {
    let ScalarValue::Str(text) = value else {
        return Ok(ScalarValue::Null);
    };
    let digits = canonical_digits(text)?;
    let uuid = (digits.len() == 32)
        .then(|| crate::types::uuid_text::parse(digits))
        .flatten()
        .ok_or_else(|| {
            let error =
                cassie_runtime::DiagnosticError::new("22P03", "invalid input length for type uuid")
                    .with_detail(format!("Expected 16 bytes, got {}.", digits.len() / 2));
            QueryError::Cassie(error.into())
        })?;
    Ok(ScalarValue::Str(uuid.hyphenated().to_string()))
}

const fn byte_width(width: IntegerWidth) -> usize {
    match width {
        IntegerWidth::I16 => 2,
        IntegerWidth::I32 => 4,
        IntegerWidth::I64 => 8,
    }
}

pub(super) fn scratch_bytes(source: &DataType) -> usize {
    IntegerWidth::from_data_type(source).map_or(0, |width| 2 * (2 + 2 * byte_width(width)))
}

pub(super) fn encode(value: &ScalarValue, width: IntegerWidth) -> Result<ScalarValue, QueryError> {
    let number = match value {
        ScalarValue::Null => return Ok(ScalarValue::Null),
        ScalarValue::Int(number) => *number,
        _ => {
            return Err(QueryError::General(
                "integer BYTEA cast requires an integer".into(),
            ))
        }
    };
    if !width.contains(number) {
        return Err(QueryError::General(width.range_message().into()));
    }
    let bytes = number.to_be_bytes();
    let bytes = &bytes[8 - byte_width(width)..];
    let mut output = String::with_capacity(2 + 2 * bytes.len());
    output.push_str("\\x");
    crate::types::bytea_input::append_hex(&mut output, bytes, || Ok::<_, QueryError>(()))?;
    Ok(ScalarValue::Str(output))
}

pub(super) fn decode(value: &ScalarValue, width: IntegerWidth) -> Result<ScalarValue, QueryError> {
    let text = match value {
        ScalarValue::Null => return Ok(ScalarValue::Null),
        ScalarValue::Str(text) => text,
        _ => return Err(invalid_bytea()),
    };
    let digits = text.strip_prefix("\\x").ok_or_else(invalid_bytea)?;
    if !digits.len().is_multiple_of(2) {
        return Err(invalid_bytea());
    }
    let byte_count = digits.len() / 2;
    if byte_count > byte_width(width) {
        return Err(QueryError::Cassie(
            IntegerByteaError::new(width, byte_count).into(),
        ));
    }
    // Short inputs are zero-extended, not sign-extended. Signedness is applied
    // only after decoding into the target integer's complete width.
    let mut bytes = [0; 8];
    for (slot, pair) in bytes[8 - byte_count..]
        .iter_mut()
        .zip(digits.as_bytes().as_chunks::<2>().0)
    {
        *slot = (crate::types::bytea_input::nibble(char::from(pair[0]))
            .map_err(|_| invalid_bytea())?
            << 4)
            | crate::types::bytea_input::nibble(char::from(pair[1]))
                .map_err(|_| invalid_bytea())?;
    }
    let value = match width {
        IntegerWidth::I16 => i64::from(i16::from_be_bytes([bytes[6], bytes[7]])),
        IntegerWidth::I32 => {
            i64::from(i32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]))
        }
        IntegerWidth::I64 => i64::from_be_bytes(bytes),
    };
    Ok(ScalarValue::Int(value))
}

fn invalid_bytea() -> QueryError {
    QueryError::General("cannot cast value to BYTEA".into())
}
