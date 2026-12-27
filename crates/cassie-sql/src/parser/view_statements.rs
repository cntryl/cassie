//! `CREATE VIEW`, `ALTER VIEW` and `DROP VIEW`.

use super::expr::split_csv;
use super::identifiers::parse_relation_path_prefix;
use super::schema::{parse_if_exists, parse_if_not_exists, parse_relation_path};
use super::{find_top_level_keyword, lexical, ParsedStatement, QueryStatement, SqlError};
use crate::ast::{
    AlterTableOperation, AlterTableStatement, CreateViewStatement, DropViewStatement,
};

struct CreateForm<'a> {
    or_replace: bool,
    recursive: bool,
    /// What follows `VIEW`.
    rest: &'a str,
}

fn create_form(sql: &str) -> Option<CreateForm<'_>> {
    [
        ("create view", false, false),
        ("create or replace view", true, false),
        ("create recursive view", false, true),
        ("create or replace recursive view", true, true),
    ]
    .into_iter()
    .find_map(|(words, or_replace, recursive)| {
        let end = lexical::pattern_end(sql, 0, words)?;
        Some(CreateForm {
            or_replace,
            recursive,
            rest: sql[end..].trim(),
        })
    })
}

pub(super) fn creates_view(sql: &str) -> bool {
    create_form(sql).is_some()
}

/// `CREATE RECURSIVE VIEW v (columns) AS query` is a view of
/// `WITH RECURSIVE v (columns) AS (query) SELECT columns FROM v`.
fn recursive_body(name: &str, columns: &[String], body: &str) -> Result<String, SqlError> {
    if columns.is_empty() {
        return Err(SqlError::syntax(
            "CREATE RECURSIVE VIEW requires a column list".into(),
        ));
    }
    let path = parse_relation_path(name)?;
    let quote = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    let local = path
        .components()
        .last()
        .map(|name| {
            if name.is_delimited() {
                quote(name.value())
            } else {
                name.value().to_owned()
            }
        })
        .ok_or_else(|| SqlError::syntax("CREATE VIEW requires a name".into()))?;
    let columns = columns
        .iter()
        .map(|column| quote(column))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(format!(
        "WITH RECURSIVE {local} ({columns}) AS ({body}) SELECT {columns} FROM {local}"
    ))
}

/// `ALTER VIEW [IF EXISTS] name` with `RENAME TO` or `OWNER TO`.
pub(super) fn parse_alter_view_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let end = lexical::pattern_end(trimmed, 0, "alter view")
        .ok_or_else(|| SqlError::syntax("expected ALTER VIEW".into()))?;
    let (if_exists, rest) = parse_if_exists(trimmed[end..].trim());
    let (table, action) = parse_relation_path_prefix(rest)?;
    let operation = if let Some(owner) =
        super::schema::parse_owner_confirmation(action, crate::ast::OwnerTarget::View)
    {
        owner?
    } else {
        let Some(end) = lexical::pattern_end(action.trim(), 0, "rename to") else {
            return Err(SqlError::unsupported(
                "ALTER VIEW supports RENAME TO and OWNER TO".to_string(),
            ));
        };
        let next = parse_relation_path(action.trim()[end..].trim())?;
        AlterTableOperation::RenameTo {
            table: next.into_string(),
        }
    };
    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::AlterTable(AlterTableStatement {
            view: true,
            table,
            if_exists,
            operation,
        }),
    })
}

pub(super) fn parse_create_view_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let CreateForm {
        or_replace,
        recursive,
        rest,
    } = create_form(trimmed).ok_or_else(|| SqlError::syntax("expected CREATE VIEW".into()))?;
    let (if_not_exists, rest) = parse_if_not_exists(rest);
    if or_replace && if_not_exists {
        return Err(SqlError::syntax(
            "CREATE OR REPLACE VIEW takes no IF NOT EXISTS".into(),
        ));
    }

    let as_pos = find_top_level_keyword(rest, 0, "as")
        .ok_or_else(|| SqlError::new("CREATE VIEW requires AS clause".into()))?;
    let target = rest[..as_pos].trim();
    let column_list = super::lexical::find_top_level_span(target, 0, "(");
    let (name, column_names) = if let Some((open, _)) = column_list {
        let close = super::find_matching_paren(target, open)
            .ok_or_else(|| SqlError::new("invalid CREATE VIEW column list".into()))?;
        if !target[close + 1..].trim().is_empty() {
            return Err(SqlError::new(
                "unexpected tokens after CREATE VIEW column list".into(),
            ));
        }
        (
            target[..open].trim(),
            super::schema::parse_column_declaration_list(&target[open + 1..close])?,
        )
    } else {
        (target, Vec::new())
    };
    if name.is_empty() {
        return Err(SqlError::new("CREATE VIEW requires a name".into()));
    }
    if super::schema::split_first_token(name).is_none_or(|(_, rest)| !rest.is_empty()) {
        return Err(SqlError::new(
            "CREATE VIEW supports only one view name".into(),
        ));
    }
    if column_names.is_empty() && column_list.is_some() {
        return Err(SqlError::new(
            "CREATE VIEW column list cannot be empty".into(),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for column in &column_names {
        if !seen.insert(crate::sql::ColumnIdentifierPath::stored_field_key(column)) {
            return Err(SqlError::duplicate_column(column));
        }
    }

    let body = rest[as_pos + 2..].trim();
    if body.is_empty() {
        return Err(SqlError::new("CREATE VIEW requires a query body".into()));
    }
    let query = if recursive {
        recursive_body(name, &column_names, body)?
    } else {
        body.to_owned()
    };

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::CreateView(CreateViewStatement {
            name: name.to_string(),
            column_names,
            if_not_exists,
            or_replace,
            query,
        }),
    })
}

pub(super) fn parse_drop_view_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let rest = trimmed[10..].trim();
    let (if_exists, rest) = parse_if_exists(rest);
    // RESTRICT is the default behavior; the option is never part of a name.
    let (cascade, rest) = match super::lexical::strip_keyword_suffix(rest, "cascade") {
        Some(rest) => (true, rest),
        None => (
            false,
            super::lexical::strip_keyword_suffix(rest, "restrict").unwrap_or(rest),
        ),
    };

    let names = split_csv(rest);
    if names.is_empty() || names.iter().any(|name| name.trim().is_empty()) {
        return Err(SqlError::new("missing view name for DROP VIEW".into()));
    }
    let mut names = names.into_iter().map(|name| name.trim().to_owned());
    let name = names.next().expect("validated DROP VIEW target list");

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::DropView(DropViewStatement {
            name,
            additional_names: names.collect(),
            if_exists,
            cascade,
        }),
    })
}
