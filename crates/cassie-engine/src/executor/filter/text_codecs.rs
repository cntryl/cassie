//! `to_char` for numbers, `to_hex`, `convert_from`, `casefold` and `unistr`.

use super::{EvalContext, FunctionCall, QueryError, RowAccess, Value};
use crate::types::typed::TypedValue;
use crate::types::DataType;
use cassie_expressions::number_format::{self, Number, PictureError};
use cassie_runtime::{CassieError, DiagnosticError};

pub(super) fn evaluate<R: RowAccess + ?Sized>(
    name: &str,
    function: &FunctionCall,
    row: &R,
    args: &[Value],
    context: EvalContext<'_>,
) -> Option<Result<Value, QueryError>> {
    if !matches!(
        name,
        "to_char" | "to_hex" | "convert_from" | "casefold" | "unistr"
    ) {
        return None;
    }
    if args.iter().any(Value::is_null) {
        return Some(Ok(Value::Null));
    }
    match (name, args) {
        ("to_char", [number, Value::String(template)]) => to_char(number, template),
        ("to_hex", [Value::Int64(value)]) => {
            let declared = function.args.first().and_then(|argument| {
                crate::executor::array_order::expression_type(row, argument, context.user_functions)
            });
            Some(Ok(Value::String(to_hex(*value, declared.as_ref()))))
        }
        ("convert_from", [Value::String(bytes), Value::String(encoding)]) => {
            Some(convert_from(bytes, encoding).map(Value::String))
        }
        ("casefold", [Value::String(text)]) => Some(Ok(Value::String(text.to_lowercase()))),
        ("unistr", [Value::String(text)]) => Some(unistr(text).map(Value::String)),
        _ => None,
    }
}

fn diagnostic(state: &'static str, message: impl Into<String>) -> QueryError {
    CassieError::from(DiagnosticError::new(state, message.into())).into()
}

fn to_char(number: &Value, template: &str) -> Option<Result<Value, QueryError>> {
    let text;
    let number = match number {
        Value::Int64(value) => {
            text = value.to_string();
            Number::Exact(&text)
        }
        Value::Float64(value) => Number::Binary {
            value: *value,
            digits: 15,
        },
        Value::Typed(TypedValue::Real(value)) => Number::Binary {
            value: f64::from(*value),
            digits: 6,
        },
        Value::Typed(value @ TypedValue::Numeric(_)) => {
            text = value.text();
            Number::Exact(&text)
        }
        _ => return None,
    };
    Some(
        number_format::to_char(number, template)
            .map(Value::String)
            .map_err(|error| match error {
                PictureError::Syntax(message) => diagnostic("42601", message),
                PictureError::Unsupported(message) => diagnostic("0A000", message),
            }),
    )
}

/// A negative INTEGER shows as 32 bits and a negative BIGINT as 64.
fn to_hex(value: i64, declared: Option<&DataType>) -> String {
    match i32::try_from(value) {
        Ok(narrow) if !matches!(declared, Some(DataType::BigInt)) => format!("{narrow:x}"),
        _ => format!("{value:x}"),
    }
}

fn convert_from(carrier: &str, encoding: &str) -> Result<String, QueryError> {
    let bytes = carrier
        .strip_prefix("\\x")
        .and_then(|digits| {
            digits
                .as_bytes()
                .chunks(2)
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| QueryError::General("invalid BYTEA function argument".into()))?;
    let name: String = encoding
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_lowercase())
        .collect();
    match name.as_str() {
        "utf8" | "unicode" | "sqlascii" => {
            let text = String::from_utf8(bytes).map_err(|error| {
                let start = error.utf8_error().valid_up_to();
                let byte = error.as_bytes().get(start).copied().unwrap_or_default();
                diagnostic(
                    "22021",
                    format!("invalid byte sequence for encoding \"UTF8\": 0x{byte:02x}"),
                )
            })?;
            if text.contains('\0') {
                return Err(diagnostic(
                    "22021",
                    "invalid byte sequence for encoding \"UTF8\": 0x00",
                ));
            }
            Ok(text)
        }
        "latin1" | "iso88591" if !bytes.contains(&0) => {
            Ok(bytes.into_iter().map(char::from).collect())
        }
        "latin1" | "iso88591" => Err(diagnostic(
            "22021",
            "invalid byte sequence for encoding \"LATIN1\": 0x00",
        )),
        _ => Err(diagnostic(
            "22023",
            format!("invalid source encoding name \"{encoding}\""),
        )),
    }
}

/// Decodes `\XXXX`, `\+XXXXXX`, `\uXXXX`, `\UXXXXXXXX` and `\\`.
fn unistr(text: &str) -> Result<String, QueryError> {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    let mut high = None;
    while let Some(position) = rest.find('\\') {
        if high.is_some() && position > 0 {
            return Err(surrogate_error());
        }
        output.push_str(&rest[..position]);
        rest = &rest[position + 1..];
        if let Some(tail) = rest.strip_prefix('\\') {
            if high.is_some() {
                return Err(surrogate_error());
            }
            output.push('\\');
            rest = tail;
            continue;
        }
        let (mark, digits) = match rest.as_bytes().first() {
            Some(b'+') => (1, 6),
            Some(b'u') => (1, 4),
            Some(b'U') => (1, 8),
            _ => (0, 4),
        };
        let code = rest
            .get(mark..mark + digits)
            .filter(|code| code.bytes().all(|digit| digit.is_ascii_hexdigit()))
            .and_then(|code| u32::from_str_radix(code, 16).ok())
            .ok_or_else(|| diagnostic("42601", "invalid Unicode escape"))?;
        rest = &rest[mark + digits..];
        match (high.take(), code) {
            (None, 0xD800..=0xDBFF) => high = Some(code),
            (Some(high), 0xDC00..=0xDFFF) => {
                let joined = 0x1_0000 + ((high - 0xD800) << 10) + (code - 0xDC00);
                output.push(char::from_u32(joined).ok_or_else(surrogate_error)?);
            }
            (Some(_), _) | (None, 0xDC00..=0xDFFF) => return Err(surrogate_error()),
            (None, _) => output.push(
                char::from_u32(code)
                    .filter(|character| *character != '\0')
                    .ok_or_else(|| diagnostic("42601", "invalid Unicode escape value"))?,
            ),
        }
    }
    if high.is_some() {
        return Err(surrogate_error());
    }
    output.push_str(rest);
    Ok(output)
}

fn surrogate_error() -> QueryError {
    diagnostic("42601", "invalid Unicode surrogate pair")
}
