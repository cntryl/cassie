//! `CREATE [LOCAL | GLOBAL] TEMP TABLE` and its `ON COMMIT` clause.
use super::clauses::{find_top_level_keyword, find_top_level_keyword_span};
use super::{lexical, parse_create_table_statement, QueryStatement, SqlError};
use crate::ast::{ParsedStatement, TemporaryTableEnd};
use cassie_core::catalog::scope::ParsedName;

/// The end of `create [local | global] temp | temporary`, if a table follows.
pub(super) fn words(lower: &str) -> Option<usize> {
    let after = |start: usize, word: &str| -> Option<usize> {
        let start = lower.len() - lexical::skip_separators(&lower[start..]).len();
        lexical::pattern_end(lower, start, word)
    };
    let start = after(0, "create")?;
    let start = ["local", "global"]
        .iter()
        .find_map(|word| after(start, word))
        .unwrap_or(start);
    let end = ["temporary", "temp"]
        .iter()
        .find_map(|word| after(start, word))?;
    after(end, "table").map(|_| end)
}

pub(super) fn parse(sql: &str, words: usize) -> Result<ParsedStatement, SqlError> {
    let removed = words - "create".len();
    let permanent = format!("create{}", &sql[words..]);
    let (permanent, end) = without_on_commit(&permanent)?;
    let mut parsed =
        parse_create_table_statement(&permanent).map_err(|error| error.offset_position(removed))?;
    sql.clone_into(&mut parsed.raw_sql);
    if let QueryStatement::CreateTable(table) = &mut parsed.statement {
        if named_schema(&table.table).is_some_and(|schema| !is_temporary(&schema)) {
            return Err(SqlError::invalid_table_definition(
                "cannot create temporary relation in non-temporary schema".to_owned(),
            ));
        }
        table.temporary = Some(end.unwrap_or(TemporaryTableEnd::Preserve));
    }
    Ok(parsed)
}

/// A `CREATE TABLE` without `TEMP`. One in the schema `pg_temp` is temporary.
pub(super) fn parse_permanent(sql: &str) -> Result<ParsedStatement, SqlError> {
    let (text, end) = without_on_commit(sql)?;
    let mut parsed = parse_create_table_statement(&text)?;
    if let QueryStatement::CreateTable(table) = &mut parsed.statement {
        if named_schema(&table.table).is_some_and(|schema| is_temporary(&schema)) {
            table.temporary = Some(end.unwrap_or(TemporaryTableEnd::Preserve));
        } else if end.is_some() {
            return Err(SqlError::invalid_table_definition(
                "ON COMMIT can only be used on temporary tables".to_owned(),
            ));
        }
    }
    sql.clone_into(&mut parsed.raw_sql);
    Ok(parsed)
}

fn named_schema(table: &crate::ast::IdentifierPath) -> Option<String> {
    match table.parsed_name().ok()? {
        ParsedName::Unqualified(_) => None,
        ParsedName::SchemaQualified { schema, .. }
        | ParsedName::DatabaseQualified { schema, .. } => Some(schema),
    }
}

fn is_temporary(schema: &str) -> bool {
    schema == "pg_temp" || cassie_core::catalog::scope::is_temporary_schema(schema)
}

/// Takes the clause out. Spaces stand in its place, so that no position moves.
fn without_on_commit(sql: &str) -> Result<(String, Option<TemporaryTableEnd>), SqlError> {
    let Some((start, clause)) = find_top_level_keyword_span(sql, 0, "on commit") else {
        return Ok((sql.to_owned(), None));
    };
    if find_top_level_keyword(sql, 0, "as").is_some_and(|query| query < start) {
        return Ok((sql.to_owned(), None));
    }
    let action = [
        ("preserve rows", TemporaryTableEnd::Preserve),
        ("delete rows", TemporaryTableEnd::DeleteRows),
        ("drop", TemporaryTableEnd::Drop),
    ];
    let word = sql.len() - lexical::skip_separators(&sql[clause..]).len();
    let Some((end, action)) = action.into_iter().find_map(|(words, action)| {
        lexical::pattern_end(sql, word, words).map(|end| (end, action))
    }) else {
        return Err(SqlError::syntax(
            "ON COMMIT takes DROP, DELETE ROWS or PRESERVE ROWS".to_owned(),
        ));
    };
    let blank = " ".repeat(end - start);
    let text = format!("{}{blank}{}", &sql[..start], &sql[end..]);
    Ok((text, Some(action)))
}
