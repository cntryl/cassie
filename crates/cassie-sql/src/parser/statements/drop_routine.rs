//! `DROP FUNCTION` and `DROP PROCEDURE`: a comma-separated list of names, each
//! with or without the argument types that tell which routine is meant.

use crate::ast::RoutineSignature;

use super::super::domain_scope::parse_declared_data_type;
use super::super::expr::split_csv;
use super::super::lexical::{find_top_level_span, matching_paren, strip_keyword_suffix};
use super::super::schema::{parse_if_exists, tokenize_schema_field};
use super::super::{
    DataType, DropFunctionStatement, DropProcedureStatement, ParsedStatement, QueryStatement,
    SqlError, SqlErrorKind,
};
use super::strip_word;

pub(in crate::parser) fn parse_drop_function_statement(
    sql: &str,
) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let (if_exists, rest) = parse_if_exists(trimmed[14..].trim());
    let (routines, cascade) = parse_routines(rest, "function", if_exists)?;

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::DropFunction(DropFunctionStatement {
            routines,
            if_exists,
            cascade,
        }),
    })
}

pub(in crate::parser) fn parse_drop_procedure_statement(
    sql: &str,
) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let (if_exists, rest) = parse_if_exists(trimmed[15..].trim());
    // Nothing depends on a procedure, so CASCADE drops the same objects.
    let (routines, _) = parse_routines(rest, "procedure", if_exists)?;

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::DropProcedure(DropProcedureStatement {
            routines,
            if_exists,
        }),
    })
}

/// The routines of a drop statement and whether it ends in `CASCADE`.
fn parse_routines(
    raw: &str,
    noun: &str,
    if_exists: bool,
) -> Result<(Vec<RoutineSignature>, bool), SqlError> {
    // RESTRICT is the default behavior. Alone, either word is a name.
    let suffix = |keyword| strip_keyword_suffix(raw, keyword).filter(|list| !list.is_empty());
    let (list, cascade) = match suffix("cascade") {
        Some(list) => (list, true),
        None => (suffix("restrict").unwrap_or(raw), false),
    };
    let routines = split_csv(list)
        .into_iter()
        .map(|routine| parse_routine(routine, noun, if_exists))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((routines, cascade))
}

fn parse_routine(raw: &str, noun: &str, if_exists: bool) -> Result<RoutineSignature, SqlError> {
    let raw = raw.trim();
    let invalid = || SqlError::new(format!("invalid argument list in DROP {noun}"));
    let (name, written) = match find_top_level_span(raw, 0, "(") {
        Some((open, _)) => {
            let close = matching_paren(raw, open)
                .filter(|close| raw[close + 1..].trim().is_empty())
                .ok_or_else(invalid)?;
            (raw[..open].trim(), Some(raw[open + 1..close].trim()))
        }
        None => (raw, None),
    };
    if name.is_empty() {
        return Err(SqlError::new(format!(
            "missing {noun} name for DROP {}",
            noun.to_ascii_uppercase()
        )));
    }

    let mut unknown_type = None;
    let args = match written {
        None => None,
        Some("") => Some(Vec::new()),
        Some(written) => {
            let mut types = Vec::new();
            for argument in split_csv(written) {
                match parse_argument_type(argument) {
                    Ok(data_type) => types.push(data_type),
                    // No routine takes a type that does not exist, and
                    // PostgreSQL skips such a name under IF EXISTS.
                    Err(error)
                        if if_exists
                            && matches!(
                                error.kind(),
                                SqlErrorKind::UndefinedObject | SqlErrorKind::Unsupported
                            ) =>
                    {
                        unknown_type = Some(error.to_string());
                    }
                    Err(error) => return Err(error),
                }
            }
            Some(types)
        }
    };

    Ok(RoutineSignature {
        name: name.to_string(),
        args,
        unknown_type,
    })
}

/// The type of one `[ IN ] [ name ] type` argument.
fn parse_argument_type(raw: &str) -> Result<DataType, SqlError> {
    let raw = raw.trim();
    let raw = strip_word(raw, "in").unwrap_or(raw);
    parse_declared_data_type(raw).or_else(|error| match tokenize_schema_field(raw).split_first() {
        Some((_, rest)) if !rest.is_empty() => parse_declared_data_type(&rest.join(" ")),
        _ => Err(error),
    })
}
