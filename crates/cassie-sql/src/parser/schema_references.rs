//! The `REFERENCES` clause of a column and of a `FOREIGN KEY` table constraint.

use std::iter::Peekable;
use std::vec::IntoIter;

use super::schema_identifiers::{parse_column_identifier_list, parse_relation_path};
use super::{find_matching_paren, SqlError};

/// Reads `table [(column)]` and returns what follows it. Without a column list
/// the binder takes the table's primary key.
pub(super) fn parse_references_target(
    raw: &str,
) -> Result<(String, Option<String>, &str), SqlError> {
    let raw = raw.trim();
    let end = table_name_end(raw);
    let name = raw[..end].trim();
    if name.is_empty() {
        return Err(SqlError::new("REFERENCES requires target table".into()));
    }
    let table = parse_relation_path(name)?;
    if table.components().is_empty() {
        return Err(SqlError::new("REFERENCES requires target table".into()));
    }
    let rest = raw[end..].trim_start();
    if !rest.starts_with('(') {
        return Ok((table.into_string(), None, rest));
    }
    let close = find_matching_paren(rest, 0)
        .ok_or_else(|| SqlError::new("REFERENCES requires closing ')'".into()))?;
    let fields = parse_column_identifier_list(rest[1..close].trim())?;
    if fields.is_empty() || fields.iter().any(|field| field.trim().is_empty()) {
        return Err(SqlError::new("REFERENCES requires target column".into()));
    }
    if fields.len() != 1 {
        return Err(SqlError::new(
            "REFERENCES supports exactly one target column".into(),
        ));
    }
    Ok((
        table.into_string(),
        fields.into_iter().next(),
        rest[close + 1..].trim_start(),
    ))
}

/// Where the table name ends: at the column list, or at a space outside quotes
/// that does not surround a `.`.
fn table_name_end(raw: &str) -> usize {
    let mut quoted = false;
    for (index, character) in raw.char_indices() {
        quoted ^= character == '"';
        if quoted {
            continue;
        }
        if character == '(' {
            return index;
        }
        if character.is_whitespace()
            && !raw[index..].trim_start().starts_with('.')
            && !raw[..index].trim_end().ends_with('.')
        {
            return index;
        }
    }
    raw.len()
}

/// Reads the clauses after a referenced table and returns the `ON DELETE` and
/// `ON UPDATE` actions. Foreign keys match `SIMPLE` and are checked at once, so
/// other match types and deferred checking are refused.
pub(super) fn take_foreign_key_actions(
    tokens: &mut Peekable<IntoIter<String>>,
) -> Result<(String, String), SqlError> {
    if tokens
        .next_if(|token| token.eq_ignore_ascii_case("match"))
        .is_some()
    {
        let kind = tokens.next().unwrap_or_default();
        if !kind.eq_ignore_ascii_case("simple") {
            return Err(SqlError::unsupported(format!(
                "MATCH {} foreign keys are not supported",
                kind.to_ascii_uppercase()
            )));
        }
    }
    let mut on_delete = None;
    let mut on_update = None;
    while tokens
        .next_if(|token| token.eq_ignore_ascii_case("on"))
        .is_some()
    {
        let event = tokens.next().unwrap_or_default();
        let action = if event.eq_ignore_ascii_case("delete") {
            &mut on_delete
        } else if event.eq_ignore_ascii_case("update") {
            &mut on_update
        } else {
            return Err(SqlError::new("ON requires DELETE or UPDATE".into()));
        };
        if action.replace(take_foreign_key_action(tokens)?).is_some() {
            return Err(SqlError::syntax(format!(
                "ON {} is given more than once",
                event.to_ascii_uppercase()
            )));
        }
    }
    take_foreign_key_timing(tokens)?;
    let no_action = || "NO ACTION".to_string();
    Ok((
        on_delete.unwrap_or_else(no_action),
        on_update.unwrap_or_else(no_action),
    ))
}

fn take_foreign_key_timing(tokens: &mut Peekable<IntoIter<String>>) -> Result<(), SqlError> {
    if tokens
        .peek()
        .is_some_and(|token| token.eq_ignore_ascii_case("not"))
    {
        let mut lookahead = tokens.clone();
        let _ = lookahead.next();
        if lookahead
            .peek()
            .is_some_and(|token| token.eq_ignore_ascii_case("deferrable"))
        {
            let _ = tokens.next();
            let _ = tokens.next();
            if tokens
                .next_if(|token| token.eq_ignore_ascii_case("initially"))
                .is_some()
            {
                take_immediate_timing(tokens)?;
            }
            return Ok(());
        }
        return Ok(());
    }
    if tokens
        .next_if(|token| token.eq_ignore_ascii_case("initially"))
        .is_some()
    {
        return take_immediate_timing(tokens);
    }
    if tokens
        .peek()
        .is_some_and(|token| token.eq_ignore_ascii_case("deferrable"))
    {
        return Err(SqlError::unsupported(
            "DEFERRABLE and INITIALLY on a foreign key are not supported".into(),
        ));
    }
    Ok(())
}

fn take_immediate_timing(tokens: &mut Peekable<IntoIter<String>>) -> Result<(), SqlError> {
    let timing = tokens.next().unwrap_or_default();
    if timing.eq_ignore_ascii_case("immediate") {
        Ok(())
    } else {
        Err(SqlError::unsupported(
            "DEFERRABLE and INITIALLY on a foreign key are not supported".into(),
        ))
    }
}

fn take_foreign_key_action(tokens: &mut Peekable<IntoIter<String>>) -> Result<String, SqlError> {
    let first = tokens
        .next()
        .ok_or_else(|| SqlError::new("FOREIGN KEY action is missing".into()))?;
    if first.eq_ignore_ascii_case("cascade") {
        return Ok("CASCADE".to_string());
    }
    if first.eq_ignore_ascii_case("restrict") {
        return Ok("RESTRICT".to_string());
    }
    if first.eq_ignore_ascii_case("no") {
        let second = tokens
            .next()
            .ok_or_else(|| SqlError::new("NO must be followed by ACTION".into()))?;
        if second.eq_ignore_ascii_case("action") {
            return Ok("NO ACTION".to_string());
        }
    }
    if first.eq_ignore_ascii_case("set") {
        let second = tokens
            .next()
            .ok_or_else(|| SqlError::new("SET must be followed by NULL or DEFAULT".into()))?;
        if second.eq_ignore_ascii_case("null") {
            return Ok("SET NULL".to_string());
        }
        if second.eq_ignore_ascii_case("default") {
            return Ok("SET DEFAULT".to_string());
        }
    }
    Err(SqlError::new(format!(
        "unsupported FOREIGN KEY action '{first}'"
    )))
}
