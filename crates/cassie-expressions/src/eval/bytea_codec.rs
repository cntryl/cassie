//! PostgreSQL 18 encode.c codec semantics for BYTEA `encode` and `decode`,
//! including its permissive Base64 padding.
//!
//! The caller supplies the interruption check, so query admission and
//! cancellation stay with the engine.

use cassie_core::types::bytea_input::{self, ByteaInputError};
use std::fmt::Write;

/// Prefix of PostgreSQL's `unrecognized encoding` diagnostic.
pub const ENCODING_ERROR_PREFIX: &str = "unrecognized encoding: \"";

/// A codec failure.
#[derive(Debug)]
pub enum CodecError<E> {
    /// Input that PostgreSQL rejects with `invalid_parameter_value`.
    Invalid(String),
    /// Malformed hex or escape BYTEA input.
    Bytea(ByteaInputError),
    /// The caller's interruption check failed.
    Check(E),
}

impl<E> From<ByteaInputError> for CodecError<E> {
    fn from(error: ByteaInputError) -> Self {
        Self::Bytea(error)
    }
}

/// Capacity of a Base64 encoding of `bytes` bytes, including line breaks.
#[must_use]
pub fn base64_capacity(bytes: usize) -> Option<usize> {
    bytes.div_ceil(3).checked_mul(4)?.checked_add(bytes / 57)
}

/// Capacity of the `unrecognized encoding` diagnostic for `format`.
#[must_use]
pub fn encoding_error_capacity(format: &str) -> Option<usize> {
    ENCODING_ERROR_PREFIX
        .len()
        .checked_add(format.len())?
        .checked_add(1)
}

/// Decodes `input` as hex, Base64 or escape text.
///
/// # Errors
///
/// Returns [`CodecError::Invalid`] for an unknown format or malformed Base64,
/// [`CodecError::Bytea`] for malformed hex or escape input, and
/// [`CodecError::Check`] when `check` interrupts the decode.
pub fn decode<E>(
    input: &str,
    format: &str,
    mut check: impl FnMut() -> Result<(), E>,
) -> Result<Vec<u8>, CodecError<E>> {
    if format.eq_ignore_ascii_case("hex") {
        return hex_bytes(input, check);
    }
    if format.eq_ignore_ascii_case("base64") {
        return base64_decode(input, check);
    }
    if !format.eq_ignore_ascii_case("escape") {
        return Err(encoding_error(format));
    }
    let mut output = Vec::with_capacity(input.len());
    bytea_input::scan_escape::<CodecError<E>>(
        input,
        || check().map_err(CodecError::Check),
        |byte| output.push(byte),
    )?;
    Ok(output)
}

/// Decodes hex BYTEA text, skipping whitespace between digit pairs.
///
/// # Errors
///
/// Returns the same errors as [`decode`] for hex input.
pub fn hex_bytes<E>(
    input: &str,
    mut check: impl FnMut() -> Result<(), E>,
) -> Result<Vec<u8>, CodecError<E>> {
    let mut output = Vec::with_capacity(input.len() / 2);
    bytea_input::scan_hex::<CodecError<E>>(
        input,
        || check().map_err(CodecError::Check),
        |byte| output.push(byte),
    )?;
    Ok(output)
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_decode<E>(
    input: &str,
    mut check: impl FnMut() -> Result<(), E>,
) -> Result<Vec<u8>, CodecError<E>> {
    let mut output = Vec::with_capacity(input.len() / 4 * 3);
    let mut position = 0;
    let mut padding = 0;
    let mut bits = 0_u32;
    for character in input.chars() {
        check().map_err(CodecError::Check)?;
        if matches!(character, ' ' | '\t' | '\n' | '\r') {
            continue;
        }
        let sextet = if character == '=' {
            if padding == 0 {
                padding = match position {
                    2 => 1,
                    3 => 2,
                    _ => {
                        return Err(CodecError::Invalid(
                            "unexpected \"=\" while decoding base64 sequence".into(),
                        ))
                    }
                };
            }
            0
        } else {
            ALPHABET
                .iter()
                .position(|byte| char::from(*byte) == character)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| {
                    CodecError::Invalid(format!(
                        "invalid symbol \"{character}\" found while decoding base64 sequence"
                    ))
                })?
        };
        bits = (bits << 6) | sextet;
        position += 1;
        if position == 4 {
            let bytes = bits.to_be_bytes();
            output.push(bytes[1]);
            if padding == 0 || padding > 1 {
                output.push(bytes[2]);
            }
            if padding == 0 || padding > 2 {
                output.push(bytes[3]);
            }
            position = 0;
            bits = 0;
        }
    }
    if position != 0 {
        return Err(CodecError::Invalid("invalid base64 end sequence".into()));
    }
    Ok(output)
}

/// Encodes `bytes` as hex, escape or Base64 text.
///
/// # Errors
///
/// Returns [`CodecError::Invalid`] for an unknown format and
/// [`CodecError::Check`] when `check` interrupts the encode.
pub fn encode<E>(
    bytes: &[u8],
    format: &str,
    mut check: impl FnMut() -> Result<(), E>,
) -> Result<String, CodecError<E>> {
    if format.eq_ignore_ascii_case("hex") {
        let mut output = String::with_capacity(bytes.len() * 2);
        bytea_input::append_hex(&mut output, bytes, || check().map_err(CodecError::Check))?;
        return Ok(output);
    }
    if format.eq_ignore_ascii_case("escape") {
        let mut output = String::with_capacity(bytes.len() * 4);
        for byte in bytes {
            check().map_err(CodecError::Check)?;
            if *byte == b'\\' {
                output.push_str("\\\\");
            } else if *byte == 0 || *byte >= 128 {
                let _ = write!(output, "\\{byte:03o}");
            } else {
                output.push(char::from(*byte));
            }
        }
        return Ok(output);
    }
    if !format.eq_ignore_ascii_case("base64") {
        return Err(encoding_error(format));
    }
    let mut output =
        String::with_capacity(base64_capacity(bytes.len()).unwrap_or_default());
    let mut line = 0;
    for chunk in bytes.chunks(3) {
        check().map_err(CodecError::Check)?;
        let bits = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for offset in 0..4 {
            output.push(if offset > chunk.len() {
                '='
            } else {
                char::from(
                    ALPHABET[usize::try_from((bits >> (18 - 6 * offset)) & 63).unwrap_or_default()],
                )
            });
        }
        if chunk.len() == 3 {
            line += 4;
            if line == 76 {
                output.push('\n');
                line = 0;
            }
        }
    }
    Ok(output)
}

fn encoding_error<E>(format: &str) -> CodecError<E> {
    let mut message = String::with_capacity(encoding_error_capacity(format).unwrap_or_default());
    message.push_str(ENCODING_ERROR_PREFIX);
    message.push_str(format);
    message.push('"');
    CodecError::Invalid(message)
}

#[cfg(test)]
mod tests {
    use super::{decode, encode, CodecError};

    #[test]
    fn should_round_trip_base64_with_permissive_padding() {
        // Arrange
        let bytes = b"abcd";

        // Act
        let encoded = encode(bytes, "base64", || Ok::<(), ()>(())).expect("encode");
        let decoded = decode(&encoded, "base64", || Ok::<(), ()>(()));

        // Assert
        assert_eq!(encoded, "YWJjZA==");
        assert_eq!(decoded.expect("decode"), bytes);
    }

    #[test]
    fn should_reject_unknown_format_with_postgresql_message() {
        // Arrange
        let format = "rot13";

        // Act
        let result = decode("", format, || Ok::<(), ()>(()));

        // Assert
        assert!(matches!(
            result,
            Err(CodecError::Invalid(message))
                if message == "unrecognized encoding: \"rot13\""
        ));
    }
}
