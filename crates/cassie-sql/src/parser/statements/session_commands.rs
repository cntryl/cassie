//! Statements that change nothing in Cassie, but that drivers and tools send:
//! `UNLISTEN`, `LOCK TABLE ... IN ACCESS SHARE MODE` and
//! `SET SESSION AUTHORIZATION`.

use crate::ast::{
    IdentifierPath, ParsedStatement, QueryStatement, SessionObjectStatement,
    SetConstraintsStatement,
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

/// `LOCK [TABLE] [ONLY] name [, ...] [IN mode MODE] [NOWAIT]`. Only the mode that
/// no statement of another session waits for is supported.
pub(in crate::parser) fn parse_lock_table(sql: &str) -> Result<ParsedStatement, SqlError> {
    let sql = sql.trim().trim_end_matches(';').trim();
    let rest = lexical::trim_separators(&sql["lock".len()..]);
    let rest = lexical::pattern_end(rest, 0, "TABLE").map_or(rest, |end| &rest[end..]);
    let (names, mode) = match crate::parser::find_top_level_keyword(rest, 0, "in") {
        Some(position) => (
            &rest[..position],
            lexical::trim_separators(&rest[position + 2..]),
        ),
        None => (rest, "ACCESS EXCLUSIVE MODE"),
    };
    if !matches!(
        mode_words(mode).as_slice(),
        ["access", "share", "mode"] | ["access", "share", "mode", "nowait"]
    ) {
        return Err(SqlError::unsupported(
            "LOCK TABLE supports only IN ACCESS SHARE MODE: Cassie has no table locks that block other sessions".into(),
        ));
    }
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
    Ok(parsed(sql, SessionObjectStatement::LockTables(tables)))
}

fn mode_words(mode: &str) -> Vec<&str> {
    const WORDS: [&str; 4] = ["access", "share", "mode", "nowait"];
    mode.split_whitespace()
        .map(|word| {
            WORDS
                .into_iter()
                .find(|known| known.eq_ignore_ascii_case(word))
                .unwrap_or(word)
        })
        .collect()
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
            ("LOCK t", "LOCK TABLE"),
            ("LOCK TABLE t IN SHARE MODE", "LOCK TABLE"),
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
