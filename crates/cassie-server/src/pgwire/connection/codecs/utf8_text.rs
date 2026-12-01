//! Binary text receive (`pq_getmsgtext`): bytes become a `String` only when
//! they are valid UTF-8 without NUL, otherwise `22021` like PostgreSQL.
use crate::types::extended::TypeInputError;
use std::io;

/// Validates binary-format character data.
///
/// # Errors
///
/// Returns an `InvalidData` error carrying SQLSTATE `22021` for malformed
/// UTF-8 or an embedded NUL byte.
pub(in crate::pgwire::connection) fn decode(bytes: &[u8]) -> io::Result<&str> {
    let invalid = std::str::from_utf8(bytes)
        .as_ref()
        .err()
        .map(std::str::Utf8Error::valid_up_to);
    let nul = bytes.iter().position(|byte| *byte == 0);
    let position = match (invalid, nul) {
        (Some(invalid), Some(nul)) => invalid.min(nul),
        (Some(position), None) | (None, Some(position)) => position,
        (None, None) => {
            return std::str::from_utf8(bytes).map_err(|_| super::invalid_data("text"));
        }
    };
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        TypeInputError::new("22021", message_at(bytes, position)),
    ))
}

fn message_at(bytes: &[u8], position: usize) -> String {
    let suffix = &bytes[position..];
    // PostgreSQL reports up to one encoded character (at most four bytes),
    // even when the character is malformed or truncated.
    let width = match suffix[0] {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    };
    let rendered: Vec<String> = suffix[..width.min(suffix.len())]
        .iter()
        .map(|byte| format!("0x{byte:02x}"))
        .collect();
    format!(
        "invalid byte sequence for encoding \"UTF8\": {}",
        rendered.join(" ")
    )
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn should_reject_nul_byte_with_22021() {
        // Arrange
        let bytes = [0x61, 0x00, 0x62];

        // Act
        let error = decode(&bytes).expect_err("NUL byte");

        // Assert
        assert_eq!(super::super::binary_error_sqlstate(&error), Some("22021"));
        assert!(error.to_string().ends_with("0x00"));
    }

    #[test]
    fn should_reject_invalid_utf8_with_22021() {
        // Arrange
        let bytes = [0x61, 0xff];

        // Act
        let error = decode(&bytes).expect_err("invalid UTF-8");

        // Assert
        assert_eq!(super::super::binary_error_sqlstate(&error), Some("22021"));
        assert!(error.to_string().ends_with("0xff"));
    }

    #[test]
    fn should_accept_valid_utf8() {
        // Arrange
        let bytes = "héllo".as_bytes();

        // Act
        let text = decode(bytes);

        // Assert
        assert_eq!(text.ok(), Some("héllo"));
    }
}
