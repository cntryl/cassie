//! The `REFERENCES` clause of a column and of a `FOREIGN KEY` table constraint.

use std::iter::Peekable;
use std::vec::IntoIter;

use cassie_core::catalog::foreign_key::{ForeignKeyColumn, ForeignKeyTerms, ForeignKeyTiming};

use super::schema_identifiers::{parse_column_identifier_list, parse_relation_path};
use super::{find_matching_paren, FieldConstraint, SqlError};

/// Reads `table [(column, ...)]` and returns what follows it. Without a column
/// list the binder takes the table's primary key.
pub(super) fn parse_references_target(raw: &str) -> Result<(String, Vec<String>, &str), SqlError> {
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
        return Ok((table.into_string(), Vec::new(), rest));
    }
    let close = find_matching_paren(rest, 0)
        .ok_or_else(|| SqlError::new("REFERENCES requires closing ')'".into()))?;
    let fields = parse_column_identifier_list(rest[1..close].trim())?;
    if fields.is_empty() || fields.iter().any(|field| field.trim().is_empty()) {
        return Err(SqlError::new("REFERENCES requires target column".into()));
    }
    Ok((table.into_string(), fields, rest[close + 1..].trim_start()))
}

/// Gives `constraint` the foreign key from `fields`, the first of which is the
/// record's own column, to the columns `targets` of `table`.
pub(super) fn declare_foreign_key(
    constraint: &mut FieldConstraint,
    fields: &[String],
    (table, targets): (String, Vec<String>),
    clauses: ForeignKeyClauses,
) -> Result<(), SqlError> {
    if !targets.is_empty() && targets.len() != fields.len() {
        return Err(SqlError::invalid_foreign_key(
            "number of referencing and referenced columns for foreign key disagree".into(),
        ));
    }
    let mut targets = targets.into_iter();
    constraint.references_table = Some(table);
    constraint.references_field = targets.next();
    constraint.foreign_key_ordinal = Some(1);
    constraint.foreign_key_on_delete = Some(clauses.on_delete);
    constraint.foreign_key_on_update = Some(clauses.on_update);
    constraint.foreign_key_terms = ForeignKeyTerms {
        further_columns: fields[1..]
            .iter()
            .map(|field| ForeignKeyColumn {
                field: field.clone(),
                references_field: targets.next(),
            })
            .collect(),
        timing: clauses.timing,
        not_valid: clauses.not_valid,
    }
    .declared();
    Ok(())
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

/// What follows the referenced table of a foreign key.
pub(super) struct ForeignKeyClauses {
    on_delete: String,
    on_update: String,
    timing: ForeignKeyTiming,
    not_valid: bool,
}

/// Reads the clauses after a referenced table. Foreign keys match `SIMPLE`, so
/// other match types are refused. Only a table constraint can be `NOT VALID`.
pub(super) fn take_foreign_key_clauses(
    tokens: &mut Peekable<IntoIter<String>>,
    of_table: bool,
) -> Result<ForeignKeyClauses, SqlError> {
    if take_word(tokens, "match") {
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
    while take_word(tokens, "on") {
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
    let (timing, not_valid) = take_attributes(tokens, of_table)?;
    let no_action = || "NO ACTION".to_string();
    Ok(ForeignKeyClauses {
        on_delete: on_delete.unwrap_or_else(no_action),
        on_update: on_update.unwrap_or_else(no_action),
        timing,
        not_valid,
    })
}

fn take_word(tokens: &mut Peekable<IntoIter<String>>, word: &str) -> bool {
    tokens
        .next_if(|token| token.eq_ignore_ascii_case(word))
        .is_some()
}

/// Reads `[NOT] DEFERRABLE`, `INITIALLY ...` and `NOT VALID`, in any order. A
/// `NOT` that starts something else stays.
fn take_attributes(
    tokens: &mut Peekable<IntoIter<String>>,
    of_table: bool,
) -> Result<(ForeignKeyTiming, bool), SqlError> {
    let mut deferrable = None;
    let mut deferred = None;
    let mut not_valid = false;
    let conflict = || SqlError::syntax("conflicting constraint properties".into());
    loop {
        if take_word(tokens, "deferrable") {
            if deferrable.replace(true).is_some() {
                return Err(conflict());
            }
        } else if take_word(tokens, "initially") {
            let timing = tokens.next().unwrap_or_default();
            let is_deferred = timing.eq_ignore_ascii_case("deferred");
            if !is_deferred && !timing.eq_ignore_ascii_case("immediate") {
                return Err(SqlError::syntax(
                    "INITIALLY requires DEFERRED or IMMEDIATE".into(),
                ));
            }
            if deferred.replace(is_deferred).is_some() {
                return Err(conflict());
            }
        } else {
            let mut ahead = tokens.clone();
            if !take_word(&mut ahead, "not") {
                break;
            }
            if take_word(&mut ahead, "deferrable") {
                if deferrable.replace(false).is_some() {
                    return Err(conflict());
                }
            } else if of_table && take_word(&mut ahead, "valid") {
                not_valid = true;
            } else {
                break;
            }
            *tokens = ahead;
        }
    }
    let timing = match (deferrable, deferred.unwrap_or_default()) {
        (Some(false), true) => {
            return Err(SqlError::syntax(
                "constraint declared INITIALLY DEFERRED must be DEFERRABLE".into(),
            ))
        }
        (_, true) => ForeignKeyTiming::InitiallyDeferred,
        (Some(true), false) => ForeignKeyTiming::Deferrable,
        _ => ForeignKeyTiming::NotDeferrable,
    };
    Ok((timing, not_valid))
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
