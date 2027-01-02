//! Option value spellings: single-quoted, `E''` and `$$` strings, quoted and
//! unquoted words, and PostgreSQL's boolean option values.

use super::{diagnostic, CopyWireFormat};
use cassie_runtime::CassieError;

/// An option value reduced to its text. Unquoted words fold to lowercase the
/// way unquoted identifiers do; quoted spellings keep their case.
pub(super) struct Word {
    pub(super) text: String,
    pub(super) quoted: bool,
}

pub(super) fn word(raw: &str) -> Word {
    let raw = raw.trim();
    for quote in ['\'', '"'] {
        if raw.len() >= 2 && raw.starts_with(quote) && raw.ends_with(quote) {
            let doubled = format!("{quote}{quote}");
            return Word {
                text: raw[1..raw.len() - 1].replace(&doubled, &quote.to_string()),
                quoted: true,
            };
        }
    }
    Word {
        text: raw.to_ascii_lowercase(),
        quoted: false,
    }
}

/// Reads a boolean option value: `true`, `false`, `on` and `off` in any
/// spelling, and the numbers 0 and 1 only when unquoted. A missing value
/// means true. Returns `None` for anything else.
pub(super) fn boolean(value: Option<&str>) -> Option<bool> {
    let Some(value) = value else {
        return Some(true);
    };
    let word = word(value);
    match (word.text.to_ascii_lowercase().as_str(), word.quoted) {
        ("true" | "on", _) | ("1", false) => Some(true),
        ("false" | "off", _) | ("0", false) => Some(false),
        _ => None,
    }
}

pub(super) fn format(raw: &str) -> Result<CopyWireFormat, CassieError> {
    let word = word(raw);
    match word.text.as_str() {
        "text" => Ok(CopyWireFormat::Text),
        "csv" => Ok(CopyWireFormat::Csv),
        "binary" => Ok(CopyWireFormat::Binary),
        other => Err(diagnostic(
            "22023",
            format!("COPY format \"{other}\" not recognized"),
        )),
    }
}

fn hex_digits(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, max: usize) -> Option<u32> {
    let mut value = None;
    for _ in 0..max {
        let Some(digit) = chars.peek().and_then(|character| character.to_digit(16)) else {
            break;
        };
        chars.next();
        value = Some(value.unwrap_or(0) * 16 + digit);
    }
    value
}

fn decode_escape_string(inner: &str) -> Result<String, CassieError> {
    let invalid = || diagnostic("22021", "invalid escape in COPY option string");
    let mut out = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\'' && chars.peek() == Some(&'\'') {
            chars.next();
            out.push('\'');
            continue;
        }
        if character != '\\' {
            out.push(character);
            continue;
        }
        let Some(escaped) = chars.next() else {
            return Err(invalid());
        };
        let decoded = match escaped {
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '0'..='7' => {
                let mut value = escaped.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    let Some(digit) = chars.peek().and_then(|next| next.to_digit(8)) else {
                        break;
                    };
                    chars.next();
                    value = value * 8 + digit;
                }
                char::from_u32(value).ok_or_else(invalid)?
            }
            'x' => char::from_u32(hex_digits(&mut chars, 2).ok_or_else(invalid)?)
                .ok_or_else(invalid)?,
            'u' => char::from_u32(hex_digits(&mut chars, 4).ok_or_else(invalid)?)
                .ok_or_else(invalid)?,
            'U' => char::from_u32(hex_digits(&mut chars, 8).ok_or_else(invalid)?)
                .ok_or_else(invalid)?,
            other => other,
        };
        out.push(decoded);
    }
    Ok(out)
}

pub(super) fn string_literal(raw: &str) -> Result<String, CassieError> {
    let raw = raw.trim();
    if !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(raw.to_owned());
    }
    if let Some(content) = crate::sql::parser::dollar_quoted_content(raw) {
        return Ok(content.to_owned());
    }
    let (escape, body) = match raw.strip_prefix(['e', 'E']) {
        Some(rest) if rest.starts_with('\'') => (true, rest),
        _ => (false, raw),
    };
    if !body.starts_with('\'') || !body.ends_with('\'') || body.len() < 2 {
        return Err(CassieError::Parse(
            "COPY option value must be a single-quoted string".to_string(),
        ));
    }
    let inner = &body[1..body.len() - 1];
    if escape {
        decode_escape_string(inner)
    } else {
        Ok(inner.replace("''", "'"))
    }
}
