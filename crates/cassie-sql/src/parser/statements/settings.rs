//! Typed setting operations preserve DEFAULT versus quoted string values.

use crate::ast::{
    Expr, ParsedStatement, QueryStatement, SetStatement, SettingAction, ShowStatement,
};
use crate::parser::{
    expr::{parse_expr_token, split_csv},
    lexical, SqlError,
};

pub(in crate::parser) fn parse_show_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let sql = sql.trim().trim_end_matches(';').trim();
    let variable = sql[4..].trim();
    let variable = if variable
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .eq(["time", "zone"])
    {
        "timezone"
    } else {
        variable
    };
    if variable.is_empty() {
        return Err(SqlError::syntax("SHOW requires a parameter".into()));
    }
    Ok(ParsedStatement {
        raw_sql: sql.to_string(),
        statement: QueryStatement::Show(ShowStatement {
            variable: variable.to_string(),
        }),
    })
}

pub(in crate::parser) fn parse_reset_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let sql = sql.trim().trim_end_matches(';').trim();
    let variable = lexical::trim_separators(&sql[5..]);
    if let Some(statement) = super::parse_reset_session_authorization(sql, variable) {
        return Ok(statement);
    }
    if variable.is_empty() || variable.split_whitespace().count() != 1 {
        return Err(SqlError::syntax(
            "RESET requires one parameter or ALL".into(),
        ));
    }
    let action = if variable.eq_ignore_ascii_case("all") {
        SettingAction::ResetAll
    } else {
        SettingAction::Reset
    };
    Ok(parsed(sql, variable, None, action))
}

pub(in crate::parser) fn parse_set_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let sql = sql.trim().trim_end_matches(';').trim();
    let argument = lexical::trim_separators(&sql[3..]);
    if let Some(statement) = super::parse_session_authorization(sql, argument) {
        return statement;
    }
    if let Some(statement) = super::parse_set_constraints(sql, argument) {
        return statement;
    }
    if lexical::pattern_end(argument, 0, "ROLE").is_some() {
        return Err(SqlError::unsupported(
            "SET ROLE is not supported in this version".into(),
        ));
    }
    if lexical::pattern_end(argument, 0, "LOCAL TRANSACTION").is_some()
        || lexical::pattern_end(argument, 0, "SESSION TRANSACTION").is_some()
    {
        return Err(SqlError::unsupported(
            "unsupported SET TRANSACTION form".into(),
        ));
    }
    let session_end = lexical::pattern_end(argument, 0, "SESSION ");
    let argument = session_end.map_or(argument, |end| &argument[end..]);
    if argument.is_empty() {
        return Err(SqlError::syntax("SET requires a parameter".into()));
    }
    let uncommented_argument = lexical::without_comments(argument);
    let normalized_argument = uncommented_argument.to_ascii_lowercase();
    let mut words = normalized_argument.split_whitespace();
    if words.next() == Some("transaction") {
        return match parse_set_transaction_isolation(sql, uncommented_argument.trim())? {
            Some(statement) => Ok(statement),
            None => Err(SqlError::unsupported(
                "unsupported SET TRANSACTION form".into(),
            )),
        };
    }
    if let Some(end) = lexical::pattern_end(argument, 0, "LOCAL ") {
        return parse_set_local(sql, &argument[end..]);
    }
    if let Some(statement) = parse_set_names(sql, argument)? {
        return Ok(statement);
    }
    if let Some(end) = lexical::pattern_end(argument, 0, "CHARACTERISTICS AS TRANSACTION ") {
        return parse_session_characteristics(sql, &argument[end..], session_end.is_some());
    }
    let (variable, value) = if let Some(end) = lexical::pattern_end(argument, 0, "TIME ZONE ") {
        ("timezone", argument[end..].trim())
    } else if let Some(end) = lexical::pattern_end(argument, 0, "SCHEMA ") {
        let Expr::StringLiteral(schema) = parse_expr_token(argument[end..].trim())? else {
            return Err(SqlError::syntax(
                "SET SCHEMA requires a schema string".into(),
            ));
        };
        // SET SCHEMA is a one-entry search_path, so protect commas and case.
        let schema = format!("\"{}\"", schema.replace('"', "\"\""));
        return Ok(parsed(sql, "search_path", Some(schema), SettingAction::Set));
    } else if let Some((position, end)) = lexical::find_top_level_span(argument, 0, "=") {
        (argument[..position].trim(), argument[end..].trim())
    } else if let Some(position) = crate::parser::find_top_level_keyword(argument, 0, "to") {
        (argument[..position].trim(), argument[position + 2..].trim())
    } else {
        return Err(SqlError::syntax("SET requires TO or = and a value".into()));
    };
    if variable.is_empty() || value.is_empty() {
        return Err(SqlError::syntax("invalid SET statement".into()));
    }
    if variable.eq_ignore_ascii_case("role")
        || variable.eq_ignore_ascii_case("session authorization")
    {
        return Err(SqlError::unsupported(
            "SET ROLE and SET SESSION AUTHORIZATION are not supported in this version".into(),
        ));
    }
    if variable.eq_ignore_ascii_case("transaction_isolation") {
        return Err(SqlError::unsupported(
            "set transaction_isolation assignments are not supported; use SET TRANSACTION ISOLATION LEVEL".into(),
        ));
    }
    if value.eq_ignore_ascii_case("DEFAULT")
        || variable == "timezone" && value.eq_ignore_ascii_case("LOCAL")
    {
        return Ok(parsed(sql, variable, None, SettingAction::SetDefault));
    }
    if value.starts_with('$') && matches!(parse_expr_token(value), Ok(Expr::Param(_))) {
        return Err(SqlError::syntax(format!(
            "syntax error at or near \"{value}\""
        )));
    }
    let value = if variable.eq_ignore_ascii_case("search_path") {
        schema_list(value)?
    } else if value.starts_with('\'') || lexical::dollar_quoted_content(value).is_some() {
        let Expr::StringLiteral(value) = parse_expr_token(value)? else {
            return Err(SqlError::syntax("invalid SET value".into()));
        };
        value
    } else {
        value.to_string()
    };
    Ok(parsed(sql, variable, Some(value), SettingAction::Set))
}

/// The entries of a `search_path`, each written as an identifier. A string
/// names one schema, whatever characters it holds.
fn schema_list(value: &str) -> Result<String, SqlError> {
    let entries = split_csv(value)
        .into_iter()
        .map(|entry| {
            let entry = entry.trim();
            if entry.is_empty() {
                return Err(SqlError::syntax("invalid SET statement".into()));
            }
            let is_name = entry.starts_with('"') || !entry.contains('\'');
            if is_name && lexical::dollar_quoted_content(entry).is_none() {
                return Ok(entry.to_owned());
            }
            let Expr::StringLiteral(schema) = parse_expr_token(entry)? else {
                return Err(SqlError::syntax("invalid SET value".into()));
            };
            Ok(format!("\"{}\"", schema.replace('"', "\"\"")))
        })
        .collect::<Result<Vec<_>, SqlError>>()?;
    Ok(entries.join(", "))
}

fn parse_session_characteristics(
    sql: &str,
    characteristics: &str,
    session: bool,
) -> Result<ParsedStatement, SqlError> {
    if !session {
        return Err(SqlError::syntax(
            "session transaction characteristics require SET SESSION".into(),
        ));
    }
    let (variable, value) = match characteristics
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["read", "only"] => ("default_transaction_read_only", "on"),
        ["read", "write"] => ("default_transaction_read_only", "off"),
        ["isolation", "level", "read", "uncommitted"] => {
            ("default_transaction_isolation", "read uncommitted")
        }
        ["isolation", "level", "read", "committed"] => {
            ("default_transaction_isolation", "read committed")
        }
        ["isolation", "level", "repeatable", "read"] => {
            ("default_transaction_isolation", "repeatable read")
        }
        ["deferrable"] => ("default_transaction_deferrable", "on"),
        ["not", "deferrable"] => ("default_transaction_deferrable", "off"),
        _ => {
            return Err(SqlError::unsupported(
                "unsupported session transaction characteristics".into(),
            ))
        }
    };
    Ok(parsed(
        sql,
        variable,
        Some(value.to_string()),
        SettingAction::Set,
    ))
}

fn parse_set_local(sql: &str, argument: &str) -> Result<ParsedStatement, SqlError> {
    let mut statement = parse_set_statement(&format!("SET {argument}"))?;
    if let QueryStatement::Set(set) = &mut statement.statement {
        if set.variable == "transaction_isolation" {
            return Err(SqlError::unsupported(
                "SET LOCAL TRANSACTION ISOLATION is not supported in this version".into(),
            ));
        }
        set.local = true;
    }
    statement.raw_sql = sql.to_string();
    Ok(statement)
}

fn parse_set_transaction_isolation(
    sql: &str,
    argument: &str,
) -> Result<Option<ParsedStatement>, SqlError> {
    let Some(modes_start) = lexical::pattern_end(argument, 0, "TRANSACTION ") else {
        return Ok(None);
    };
    let modes = argument[modes_start..].trim();
    if let Some(end) = lexical::pattern_end(modes, 0, "ISOLATION LEVEL") {
        let bare = match modes[end..].trim().to_ascii_lowercase().as_str() {
            "read committed" => Some("read committed"),
            "read uncommitted" => Some("read uncommitted"),
            "repeatable read" => Some("repeatable read"),
            "serializable" => Some("serializable"),
            _ => None,
        };
        if let Some(isolation) = bare {
            return Ok(Some(parsed(
                sql,
                "transaction_isolation",
                Some(isolation.to_owned()),
                SettingAction::Set,
            )));
        }
    }
    if super::transaction::parse_transaction_modes(modes).is_err() {
        return Err(SqlError::unsupported(
            "unsupported transaction isolation level".into(),
        ));
    }
    Ok(Some(parsed(
        sql,
        "transaction_modes",
        Some(modes.to_ascii_lowercase()),
        SettingAction::Set,
    )))
}

fn parse_set_names(sql: &str, argument: &str) -> Result<Option<ParsedStatement>, SqlError> {
    let Some(end) = lexical::pattern_end(argument, 0, "NAMES") else {
        return Ok(None);
    };
    let value = lexical::trim_separators(&argument[end..]);
    if value.starts_with('=') || lexical::pattern_end(value, 0, "TO").is_some() {
        return Ok(None);
    }
    if value.is_empty() || value.eq_ignore_ascii_case("DEFAULT") {
        return Ok(Some(parsed(
            sql,
            "client_encoding",
            None,
            SettingAction::SetDefault,
        )));
    }
    if !value.starts_with('\'') && lexical::dollar_quoted_content(value).is_none() {
        return Err(SqlError::syntax(
            "SET NAMES requires a string encoding name or DEFAULT".into(),
        ));
    }
    let Expr::StringLiteral(value) = parse_expr_token(value)? else {
        return Err(SqlError::syntax(
            "SET NAMES requires a string encoding name or DEFAULT".into(),
        ));
    };
    Ok(Some(parsed(
        sql,
        "client_encoding",
        Some(value),
        SettingAction::Set,
    )))
}

fn parsed(
    sql: &str,
    variable: &str,
    value: Option<String>,
    action: SettingAction,
) -> ParsedStatement {
    ParsedStatement {
        raw_sql: sql.to_string(),
        statement: QueryStatement::Set(SetStatement {
            variable: variable.to_ascii_lowercase(),
            value,
            action,
            local: false,
        }),
    }
}
