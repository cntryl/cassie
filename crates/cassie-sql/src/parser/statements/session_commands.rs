//! Small statements that drivers and tools send: `UNLISTEN`, `LOCK TABLE`,
//! `SET CONSTRAINTS` and `SET SESSION AUTHORIZATION`.

use crate::ast::{
    IdentifierPath, LockTablesStatement, ParsedStatement, QueryStatement, SessionObjectStatement,
    SetConstraintsStatement, TableLockMode,
};
use crate::parser::{expr::split_csv, lexical, schema::parse_relation_path, SqlError};

fn parsed(sql: &str, statement: SessionObjectStatement) -> ParsedStatement {
    ParsedStatement {
        raw_sql: sql.to_string(),
        statement: QueryStatement::SessionObject(statement),
    }
}

/// `SET SESSION AUTHORIZATION {name | DEFAULT}`, from the text after `SET`.
pub(in crate::parser) fn parse_session_authorization(
    sql: &str,
    argument: &str,
) -> Option<Result<ParsedStatement, SqlError>> {
    let end = lexical::pattern_end(argument, 0, "SESSION AUTHORIZATION")?;
    let role = lexical::trim_separators(&argument[end..]);
    if role.is_empty() || role.split_whitespace().count() != 1 && !role.starts_with(['"', '\'']) {
        return Some(Err(SqlError::syntax(
            "SET SESSION AUTHORIZATION requires a role or DEFAULT".into(),
        )));
    }
    let quoted = |quote: char| {
        role.strip_prefix(quote)
            .and_then(|role| role.strip_suffix(quote))
    };
    let role = if role.eq_ignore_ascii_case("default") {
        None
    } else {
        Some(
            quoted('"')
                .or_else(|| quoted('\''))
                .map_or_else(|| role.to_lowercase(), str::to_owned),
        )
    };
    Some(Ok(parsed(
        sql,
        SessionObjectStatement::SetSessionAuthorization(role),
    )))
}

/// `SET CONSTRAINTS {ALL | name, ...} {DEFERRED | IMMEDIATE}`, from the text
/// after `SET`.
pub(in crate::parser) fn parse_set_constraints(
    sql: &str,
    argument: &str,
) -> Option<Result<ParsedStatement, SqlError>> {
    let end = lexical::pattern_end(argument, 0, "CONSTRAINTS")?;
    let argument = lexical::without_comments(&argument[end..]);
    Some(
        set_constraints(argument.trim())
            .map(|statement| parsed(sql, SessionObjectStatement::SetConstraints(statement))),
    )
}

fn set_constraints(argument: &str) -> Result<SetConstraintsStatement, SqlError> {
    let split = argument
        .rfind(char::is_whitespace)
        .map(|at| (argument[..at].trim(), argument[at..].trim()));
    let deferred = match split {
        Some((_, mode)) if mode.eq_ignore_ascii_case("deferred") => true,
        Some((_, mode)) if mode.eq_ignore_ascii_case("immediate") => false,
        _ => {
            return Err(SqlError::syntax(
                "SET CONSTRAINTS requires DEFERRED or IMMEDIATE".into(),
            ))
        }
    };
    let list = split.map_or("", |(list, _)| list);
    let names = if list.eq_ignore_ascii_case("all") {
        None
    } else {
        Some(
            split_csv(list)
                .into_iter()
                .map(|name| parse_relation_path(name.trim()))
                .collect::<Result<Vec<_>, _>>()?,
        )
    };
    Ok(SetConstraintsStatement { names, deferred })
}

/// `RESET SESSION AUTHORIZATION`, from the text after `RESET`.
pub(in crate::parser) fn parse_reset_session_authorization(
    sql: &str,
    argument: &str,
) -> Option<ParsedStatement> {
    let end = lexical::pattern_end(argument, 0, "SESSION AUTHORIZATION")?;
    lexical::trim_separators(&argument[end..])
        .is_empty()
        .then(|| parsed(sql, SessionObjectStatement::ResetSessionAuthorization))
}

/// `UNLISTEN {channel | *}`. No session listens, so there is nothing to end.
pub(in crate::parser) fn parse_unlisten(sql: &str) -> Result<ParsedStatement, SqlError> {
    let sql = sql.trim().trim_end_matches(';').trim();
    let channel = lexical::trim_separators(&sql["unlisten".len()..]);
    if channel.is_empty() || channel.split_whitespace().count() != 1 && !channel.starts_with('"') {
        return Err(SqlError::syntax("UNLISTEN requires a channel or *".into()));
    }
    Ok(parsed(sql, SessionObjectStatement::Unlisten))
}

/// `LOCK [TABLE] [ONLY] name [, ...] [IN mode MODE] [NOWAIT]`.
pub(in crate::parser) fn parse_lock_table(sql: &str) -> Result<ParsedStatement, SqlError> {
    let sql = sql.trim().trim_end_matches(';').trim();
    let rest = lexical::trim_separators(&sql["lock".len()..]);
    let rest = lexical::pattern_end(rest, 0, "TABLE").map_or(rest, |end| &rest[end..]);
    let nowait = crate::parser::find_top_level_keyword(rest, 0, "nowait")
        .filter(|position| lexical::trim_separators(&rest[position + "nowait".len()..]).is_empty());
    let rest = nowait.map_or(rest, |position| &rest[..position]);
    let (names, mode) = match crate::parser::find_top_level_keyword(rest, 0, "in") {
        Some(position) => (&rest[..position], lock_mode(&rest[position + 2..])?),
        None => (rest, TableLockMode::Exclusive),
    };
    let tables = split_csv(names)
        .iter()
        .map(|name| {
            let name = lexical::trim_separators(name);
            let name = lexical::pattern_end(name, 0, "ONLY").map_or(name, |end| &name[end..]);
            parse_relation_path(lexical::trim_separators(name).trim_end_matches('*').trim())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if tables.is_empty() || tables.iter().any(IdentifierPath::is_empty) {
        return Err(SqlError::syntax("LOCK TABLE requires a table".into()));
    }
    Ok(parsed(
        sql,
        SessionObjectStatement::LockTables(LockTablesStatement {
            tables,
            mode,
            nowait: nowait.is_some(),
        }),
    ))
}

fn lock_mode(mode: &str) -> Result<TableLockMode, SqlError> {
    const MODES: [(&str, TableLockMode); 8] = [
        ("access share", TableLockMode::AccessShare),
        ("row share", TableLockMode::Write),
        ("row exclusive", TableLockMode::Write),
        ("share update exclusive", TableLockMode::Exclusive),
        ("share", TableLockMode::Exclusive),
        ("share row exclusive", TableLockMode::Exclusive),
        ("exclusive", TableLockMode::Exclusive),
        ("access exclusive", TableLockMode::Exclusive),
    ];
    let words = lexical::without_comments(mode).to_ascii_lowercase();
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    words
        .strip_suffix(" mode")
        .and_then(|name| MODES.iter().find(|(known, _)| *known == name))
        .map(|(_, mode)| *mode)
        .ok_or_else(|| SqlError::syntax(format!("\"{words}\" is not a mode of LOCK TABLE")))
}

/// Refuses `FOR UPDATE` and the other row locking clauses by name.
pub(in crate::parser) fn refuse_row_locking(query: &str) -> Result<(), SqlError> {
    const CLAUSES: [&str; 4] = ["NO KEY UPDATE", "KEY SHARE", "UPDATE", "SHARE"];
    let mut from = 0;
    while let Some(position) = crate::parser::find_top_level_keyword(query, from, "for") {
        from = position + "for".len();
        let locking = lexical::trim_separators(&query[from..]);
        if let Some(clause) = CLAUSES
            .iter()
            .find(|clause| lexical::pattern_end(locking, 0, clause).is_some())
        {
            return Err(SqlError::unsupported(format!(
                "FOR {clause} is not supported: a query cannot lock rows"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::parser::parse_statement;

    /// Refs #2475, #2525, #2547.
    #[test]
    fn should_name_the_statement_or_clause_that_it_refuses() {
        // Arrange
        let refused = [
            ("SELECT id FROM t FOR UPDATE", "FOR UPDATE"),
            (
                "SELECT id FROM t LIMIT 1 FOR NO KEY UPDATE SKIP LOCKED",
                "FOR NO KEY UPDATE",
            ),
            ("TABLE t FOR KEY SHARE NOWAIT", "FOR KEY SHARE"),
            ("LISTEN ch", "LISTEN"),
            ("NOTIFY ch, 'x'", "NOTIFY"),
            ("LOCK TABLE t IN SHARED MODE", "shared mode"),
            ("LOCK TABLE t IN SHARE", "\"share\""),
            ("LOCK TABLE", "empty identifier"),
        ];

        for (sql, name) in refused {
            // Act
            let error = parse_statement(sql).unwrap_err().to_string();

            // Assert
            assert!(error.contains(name), "{sql}: {error}");
        }
    }

    /// Refs #2475.
    #[test]
    fn should_not_take_other_uses_of_for_as_a_locking_clause() {
        // Arrange
        let accepted = [
            "SELECT substring('abc' FROM 1 FOR 2)",
            "SELECT 'x FOR UPDATE' FROM t",
            "SELECT \"for\" FROM t WHERE a = 1 /* FOR UPDATE */",
            "LOCK TABLE ONLY a, public.b IN ACCESS SHARE MODE NOWAIT",
            "LOCK t",
            "LOCK t NOWAIT",
            "LOCK TABLE \"nowait\", \"in\" IN share /* x */ ROW exclusive mode",
            "UNLISTEN ch",
        ];

        for sql in accepted {
            // Act
            let parsed = parse_statement(sql);

            // Assert
            assert!(parsed.is_ok(), "{sql}: {:?}", parsed.err());
        }
    }
}
