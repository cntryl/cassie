//! The clauses of a routine declaration: `AS`, `LANGUAGE` and, for a function,
//! the volatility, in any order as PostgreSQL reads them. A function writes
//! them after `RETURNS type`, a procedure after its arguments.

use super::super::expr::parse_string_literal;
use super::super::{find_top_level_keyword, lexical, SqlError, Volatility};

/// The words that start a clause.
const CLAUSES: [&str; 5] = ["as", "language", "immutable", "stable", "volatile"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Routine {
    Function,
    Procedure,
}

pub(super) struct RoutineClauses {
    pub(super) body: String,
    pub(super) volatility: Volatility,
}

/// One clause other than `AS`.
enum Clause<'a> {
    Language(&'a str),
    Volatility(Volatility),
}

/// The clauses read so far.
#[derive(Default)]
struct Written {
    language: bool,
    volatility: Option<Volatility>,
}

impl Written {
    fn add(&mut self, clause: Clause<'_>, routine: Routine) -> Result<(), SqlError> {
        let twice = match clause {
            Clause::Language(name) => {
                check_language(name)?;
                std::mem::replace(&mut self.language, true)
            }
            Clause::Volatility(_) if routine == Routine::Procedure => {
                return Err(SqlError::diagnostic(
                    "42P13",
                    "invalid attribute in procedure definition".into(),
                ));
            }
            Clause::Volatility(volatility) => self.volatility.replace(volatility).is_some(),
        };
        if twice {
            return Err(SqlError::syntax("conflicting or redundant options".into()));
        }
        Ok(())
    }
}

/// Where the first clause starts, which ends the type after `RETURNS`.
pub(super) fn first_clause(text: &str) -> Option<usize> {
    CLAUSES
        .iter()
        .filter_map(|word| find_top_level_keyword(text, 0, word))
        .min()
}

/// Reads every clause of `text`.
pub(super) fn parse(text: &str, routine: Routine) -> Result<RoutineClauses, SqlError> {
    let mut written = Written::default();
    let mut rest = text.trim();
    while let Some((clause, after)) = leading_clause(rest) {
        written.add(clause, routine)?;
        rest = after;
    }
    let noun = match routine {
        Routine::Function => "FUNCTION",
        Routine::Procedure => "PROCEDURE",
    };
    let after = match lexical::pattern_end(rest, 0, "as") {
        Some(end) => rest[end..].trim(),
        None if find_top_level_keyword(rest, 0, "as").is_some() => {
            let (word, _) = first_word(rest);
            return Err(SqlError::unsupported(format!(
                "unsupported routine clause '{word}'"
            )));
        }
        None => "",
    };
    if after.is_empty() {
        return Err(SqlError::new(format!("CREATE {noun} requires AS clause")));
    }

    let (body, trailing) = split_body(after);
    for clause in trailing {
        written.add(clause, routine)?;
    }

    let dollar_quoted = body.starts_with('$');
    let mut body = body_text(body, routine)?;
    if routine == Routine::Function && (dollar_quoted || written.language) {
        body = scalar_select_body(&body);
    }
    Ok(RoutineClauses {
        body,
        volatility: written.volatility.unwrap_or(Volatility::Volatile),
    })
}

/// The clause other than `AS` that `text` starts with, and what follows it.
fn leading_clause(text: &str) -> Option<(Clause<'_>, &str)> {
    let (word, after) = first_word(text);
    if word.eq_ignore_ascii_case("language") {
        let (name, after) = first_word(after);
        return Some((Clause::Language(name), after));
    }
    volatility_of(word).map(|volatility| (Clause::Volatility(volatility), after))
}

/// The body and the clauses that follow it. Only a quoted body ends before
/// them; an unquoted one is all of the text.
fn split_body(text: &str) -> (&str, Vec<Clause<'_>>) {
    let Some(end) = quoted_token_end(text) else {
        return (text, Vec::new());
    };
    let mut rest = text[end..].trim_start();
    let mut clauses = Vec::new();
    while let Some((clause, next)) = leading_clause(rest) {
        clauses.push(clause);
        rest = next;
    }
    if rest.is_empty() {
        (&text[..end], clauses)
    } else {
        (text, Vec::new())
    }
}

/// Where the closed quoted token that `text` starts with ends.
fn quoted_token_end(text: &str) -> Option<usize> {
    if text.starts_with('$') {
        return lexical::dollar_quoted_end(text, 0)
            .filter(|&end| lexical::dollar_quoted_content(&text[..end]).is_some());
    }
    let quote = usize::from(text.starts_with(['E', 'e']));
    let mark = text[quote..]
        .chars()
        .next()
        .filter(|mark| matches!(mark, '\'' | '"'))?;
    lexical::quoted_end(text, quote).filter(|&end| end > quote + 1 && text[..end].ends_with(mark))
}

fn first_word(text: &str) -> (&str, &str) {
    text.split_once(char::is_whitespace)
        .map_or((text, ""), |(word, rest)| (word, rest.trim_start()))
}

fn volatility_of(word: &str) -> Option<Volatility> {
    [
        ("immutable", Volatility::Immutable),
        ("stable", Volatility::Stable),
        ("volatile", Volatility::Volatile),
    ]
    .into_iter()
    .find_map(|(name, volatility)| word.eq_ignore_ascii_case(name).then_some(volatility))
}

/// Accepts `sql`, written as a word or in quotes, which keep its case.
fn check_language(written: &str) -> Result<(), SqlError> {
    let quoted = ['\'', '"'].into_iter().find_map(|quote| {
        written
            .strip_prefix(quote)
            .and_then(|name| name.strip_suffix(quote))
    });
    let name = quoted.map_or_else(|| written.to_ascii_lowercase(), str::to_owned);
    match name.as_str() {
        "sql" => Ok(()),
        "plpgsql" | "c" | "internal" => Err(SqlError::unsupported(format!(
            "LANGUAGE {name} is not supported; use LANGUAGE sql"
        ))),
        _ => Err(SqlError::undefined_object(format!(
            "language \"{name}\" does not exist"
        ))),
    }
}

/// The text of a body as written: dollar quoted, a string literal, in double
/// quotes or unquoted.
fn body_text(token: &str, routine: Routine) -> Result<String, SqlError> {
    if token.starts_with('$') {
        return match lexical::dollar_quoted_content(token) {
            Some(body) => not_empty(body.to_owned(), routine),
            None => Err(dollar_quote_error(token)),
        };
    }
    let enclosed = |quote: char| token.len() > 1 && token.ends_with(quote);
    if ["'", "E'", "e'"]
        .into_iter()
        .any(|open| token.starts_with(open))
    {
        return match parse_string_literal(token) {
            Ok(body) => not_empty(body.unwrap_or_default(), routine),
            // An earlier version read a procedure body from quote to quote,
            // with its inner quotes written once.
            Err(_)
                if routine == Routine::Procedure && token.starts_with('\'') && enclosed('\'') =>
            {
                Ok(token[1..token.len() - 1].to_owned())
            }
            Err(error) => Err(error),
        };
    }
    if token.starts_with('"') && enclosed('"') {
        return Ok(token[1..token.len() - 1].to_owned());
    }
    Ok(token.to_owned())
}

/// Whether text follows the closing delimiter, or there is none.
fn dollar_quote_error(token: &str) -> SqlError {
    let closed = lexical::dollar_quoted_end(token, 0)
        .is_some_and(|end| lexical::dollar_quoted_content(&token[..end]).is_some());
    SqlError::new(if closed {
        "unexpected clause after function body".into()
    } else {
        "unterminated dollar-quoted function body".into()
    })
}

/// A function states its empty body here, a procedure when it is bound.
fn not_empty(body: String, routine: Routine) -> Result<String, SqlError> {
    if routine == Routine::Function && body.trim().is_empty() {
        return Err(SqlError::new("empty function/procedure body".into()));
    }
    Ok(body)
}

/// The expression of a function body that is written as `SELECT expression`.
fn scalar_select_body(body: &str) -> String {
    let body = body.trim().trim_end_matches(';').trim_end();
    if body
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("select"))
        && body.as_bytes().get(6).is_some_and(u8::is_ascii_whitespace)
    {
        body[7..].trim_start().to_string()
    } else {
        body.to_string()
    }
}
