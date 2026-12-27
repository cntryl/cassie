//! Parse an identifier path with PostgreSQL's scalar text rules.

use cassie_runtime::DiagnosticError;

use super::{invalid_function_signature, require_arg_count_range, QueryError, Value};

pub(super) fn evaluate(name: &str, args: &[Value]) -> Result<Value, QueryError> {
    require_arg_count_range(name, args, 1..=2)?;
    if args.iter().any(|argument| matches!(argument, Value::Null)) {
        return Ok(Value::Null);
    }
    let (input, strict) = match args {
        [Value::String(input)] => (input.as_str(), true),
        [Value::String(input), Value::Bool(strict)] => (input.as_str(), *strict),
        _ => return Err(invalid_function_signature(name)),
    };
    let elements = components(input, strict)?;
    crate::types::SqlArray::from_elements(elements)
        .map(Value::Array)
        .map_err(QueryError::General)
}

fn components(input: &str, strict: bool) -> Result<Vec<Value>, QueryError> {
    let space = |ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000b}' | '\u{000c}');
    let mut remaining = input.trim_start_matches(space);
    let mut components = Vec::new();
    loop {
        let (component, tail) = if let Some(quoted) = remaining.strip_prefix('"') {
            let (component, tail) =
                quoted_identifier(quoted).map_err(|detail| invalid(input, Some(detail)))?;
            (component, tail)
        } else {
            let Some((component, tail)) = unquoted_identifier(remaining) else {
                let detail =
                    (!components.is_empty()).then_some(r#"No valid identifier after "."."#);
                return Err(invalid(input, detail));
            };
            (component.to_ascii_lowercase(), tail)
        };
        components.push(Value::String(component));
        let tail = tail.trim_start_matches(space);
        if let Some(after_dot) = tail.strip_prefix('.') {
            remaining = after_dot.trim_start_matches(space);
        } else if strict && !tail.is_empty() {
            return Err(invalid(input, None));
        } else {
            return Ok(components);
        }
    }
}

fn quoted_identifier(input: &str) -> Result<(String, &str), &'static str> {
    let mut component = String::new();
    let mut chars = input.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch == '"' {
            if chars.next_if(|(_, next)| *next == '"').is_none() {
                if component.is_empty() {
                    return Err("Quoted identifier must not be empty.");
                }
                return Ok((component, &input[index + 1..]));
            }
        }
        component.push(ch);
    }
    Err("String has unclosed double quotes.")
}

fn unquoted_identifier(input: &str) -> Option<(&str, &str)> {
    let start = |ch: char| ch.is_ascii_alphabetic() || ch == '_' || !ch.is_ascii();
    if !input.chars().next().is_some_and(start) {
        return None;
    }
    let end = input
        .find(|ch: char| !(start(ch) || ch.is_ascii_digit() || ch == '$'))
        .unwrap_or(input.len());
    Some(input.split_at(end))
}

fn invalid(input: &str, detail: Option<&str>) -> QueryError {
    let mut diagnostic = DiagnosticError::new(
        "22023",
        format!("string is not a valid identifier: \"{input}\""),
    );
    if let Some(detail) = detail {
        diagnostic = diagnostic.with_detail(detail);
    }
    QueryError::Cassie(diagnostic.into())
}
