//! `JSON_VALUE`, `JSON_QUERY` and `IS JSON`, written as calls of internal functions.

use super::super::{clauses::find_top_level_keyword_span, lexical, SqlError};
use super::{parse_comparison_expression, parse_expression};
use crate::ast::{Expr, FunctionCall};

const REFUSED: [&str; 3] = ["passing", "keep quotes", "omit quotes"];

fn call(name: &str, args: Vec<Expr>) -> Expr {
    Expr::Function(Box::new(FunctionCall {
        name: name.to_owned(),
        args,
        ..FunctionCall::default()
    }))
}

/// `value` as a `CAST` to the type that `type_name` writes.
fn cast(value: Expr, type_name: &str) -> Result<Expr, SqlError> {
    let mut target = parse_expression(&format!("CAST(NULL AS {type_name})"))?;
    if let Expr::Cast { expr, .. } = &mut target {
        **expr = value;
    }
    Ok(target)
}

/// What to return for an empty result or an error.
struct Behavior<'a> {
    word: &'static str,
    default: Option<&'a str>,
}

/// Reads `[behavior] ON EMPTY` or `ON ERROR` from the end of `clauses`.
fn behavior<'a>(clauses: &'a str, event: &str) -> Result<(&'a str, Behavior<'a>), SqlError> {
    let null = Behavior {
        word: "null",
        default: None,
    };
    let Some(rest) = lexical::strip_keyword_suffix(clauses, event) else {
        return Ok((clauses, null));
    };
    for (written, word) in [
        ("null", "null"),
        ("error", "error"),
        ("empty array", "array"),
        ("empty object", "object"),
        ("empty", "array"),
    ] {
        if let Some(rest) = lexical::strip_keyword_suffix(rest, written) {
            let behavior = Behavior {
                word,
                default: None,
            };
            return Ok((rest, behavior));
        }
    }
    let mut last = None;
    let mut from = 0;
    while let Some((position, end)) = find_top_level_keyword_span(rest, from, "default") {
        last = Some((position, end));
        from = end;
    }
    let (position, end) =
        last.ok_or_else(|| SqlError::syntax(format!("invalid behavior before {event}")))?;
    let behavior = Behavior {
        word: "default",
        default: Some(lexical::trim_separators(&rest[end..])),
    };
    Ok((lexical::trim_separators(&rest[..position]), behavior))
}

/// `JSON_VALUE(...)` or `JSON_QUERY(...)`, when `raw` is one.
pub(super) fn parse(raw: &str) -> Result<Option<Expr>, SqlError> {
    let Some(open) = raw.find('(') else {
        return Ok(None);
    };
    let name = raw[..open].trim();
    let query = name.eq_ignore_ascii_case("json_query");
    if !query && !name.eq_ignore_ascii_case("json_value") {
        return Ok(None);
    }
    if lexical::matching_paren(raw, open) != Some(raw.len() - 1) {
        return Ok(None);
    }
    let body = &raw[open + 1..raw.len() - 1];
    if let Some(clause) = REFUSED
        .iter()
        .find(|clause| find_top_level_keyword_span(body, 0, clause).is_some())
    {
        return Err(SqlError::unsupported(format!(
            "{} is not supported in {}",
            clause.to_uppercase(),
            name.to_uppercase()
        )));
    }
    let Some((comma, end)) = lexical::find_next_top_level_span(body, 0, ",") else {
        return Err(SqlError::syntax(format!(
            "{} requires a document and a path",
            name.to_uppercase()
        )));
    };
    let document = parse_expression(&body[..comma])?;
    let (rest, on_error) = behavior(lexical::trim_separators(&body[end..]), "on error")?;
    let (rest, on_empty) = behavior(rest, "on empty")?;
    let (rest, wrapper) = wrapper(rest, query);
    let (path, returning) = match find_top_level_keyword_span(rest, 0, "returning") {
        Some((position, end)) => (
            &rest[..position],
            Some(lexical::trim_separators(&rest[end..])),
        ),
        None => (rest, None),
    };
    let own_type = if query { "jsonb" } else { "text" };
    let kind = returning.unwrap_or(own_type);
    if query
        && !["json", "jsonb", "text"]
            .iter()
            .any(|allowed| kind.eq_ignore_ascii_case(allowed))
    {
        return Err(SqlError::unsupported(
            "JSON_QUERY supports RETURNING json, jsonb and text".into(),
        ));
    }
    let default = |behavior: &Behavior<'_>| match behavior.default {
        Some(default) => cast(parse_expression(default)?, own_type),
        None => Ok(Expr::Null),
    };
    let text = |text: &str| Expr::StringLiteral(text.to_owned());
    let value = call(
        if query {
            "_cassie_json_query"
        } else {
            "_cassie_json_value"
        },
        vec![
            document,
            parse_expression(path)?,
            text(if query { wrapper } else { kind }),
            text(on_empty.word),
            default(&on_empty)?,
            text(on_error.word),
            default(&on_error)?,
        ],
    );
    if kind.eq_ignore_ascii_case(own_type) {
        Ok(Some(value))
    } else {
        cast(value, kind).map(Some)
    }
}

fn wrapper(rest: &str, query: bool) -> (&str, &'static str) {
    if query {
        for (written, word) in [
            ("without array wrapper", "none"),
            ("without wrapper", "none"),
            ("with conditional array wrapper", "conditional"),
            ("with conditional wrapper", "conditional"),
            ("with unconditional array wrapper", "always"),
            ("with unconditional wrapper", "always"),
            ("with array wrapper", "always"),
            ("with wrapper", "always"),
        ] {
            if let Some(rest) = lexical::strip_keyword_suffix(rest, written) {
                return (rest, word);
            }
        }
    }
    (rest, "none")
}

/// A literal or a parameter without a type is a text here.
fn text_when_untyped(value: Expr) -> Result<Expr, SqlError> {
    match value {
        Expr::StringLiteral(_) | Expr::Null | Expr::Param(_) => cast(value, "text"),
        value => Ok(value),
    }
}

/// `value IS [NOT] JSON [VALUE | SCALAR | ARRAY | OBJECT] [WITH UNIQUE [KEYS]]`.
pub(super) fn parse_is_json(raw: &str) -> Result<Option<Expr>, SqlError> {
    // Most predicates do not end in one of these words.
    let last = raw
        .rsplit(|character: char| !character.is_ascii_alphabetic())
        .next()
        .unwrap_or_default();
    if ![
        "json", "value", "scalar", "array", "object", "unique", "keys",
    ]
    .iter()
    .any(|word| last.eq_ignore_ascii_case(word))
    {
        return Ok(None);
    }
    let mut rest = raw;
    let mut unique = false;
    for (written, checks) in [
        ("without unique keys", false),
        ("without unique", false),
        ("with unique keys", true),
        ("with unique", true),
    ] {
        if let Some(operand) = lexical::strip_keyword_suffix(rest, written) {
            rest = operand;
            unique = checks;
            break;
        }
    }
    for (written, kind) in [
        ("json value", "value"),
        ("json scalar", "scalar"),
        ("json array", "array"),
        ("json object", "object"),
        ("json", "value"),
    ] {
        for (test, negated) in [(" is not ", true), (" is ", false)] {
            let Some(operand) = lexical::strip_keyword_suffix(rest, &format!("{test}{written}"))
            else {
                continue;
            };
            let test = call(
                "_cassie_is_json",
                vec![
                    text_when_untyped(parse_comparison_expression(operand)?)?,
                    Expr::StringLiteral(kind.to_owned()),
                    Expr::BoolLiteral(unique),
                ],
            );
            return Ok(Some(if negated {
                Expr::Not {
                    expr: Box::new(test),
                }
            } else {
                test
            }));
        }
    }
    Ok(None)
}
