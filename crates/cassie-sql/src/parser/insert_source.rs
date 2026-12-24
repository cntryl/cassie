//! The source of an `INSERT`: where it starts after the target, and the forms
//! PostgreSQL reads there, with a `WITH` list, as `TABLE` or in parentheses.

use super::clauses::{find_top_level_keyword, strip_parentheses};
use super::lexical::{comment_end, matching_paren, pattern_end, quoted_end, skip_separators};
use super::{parse_statement, SqlError};
use crate::ast::{CteQuery, QueryStatement, SelectStatement};

/// Where the source begins: at a keyword that starts `VALUES` or a query, or at
/// a `(` that opens a parenthesized one.
pub(super) fn source_start(raw: &str) -> Option<usize> {
    ["values", "select", "table", "with"]
        .into_iter()
        .filter_map(|keyword| find_top_level_keyword(raw, 0, keyword))
        .chain(parenthesized_query_start(raw))
        .min()
}

/// The first top-level `(` that opens a query. The one before it, if any, is
/// the column list.
fn parenthesized_query_start(raw: &str) -> Option<usize> {
    let mut index = 0;
    while let Some(character) = raw[index..].chars().next() {
        if let Some(end) = quoted_end(raw, index).or_else(|| comment_end(raw, index)) {
            index = end;
        } else if character == '(' {
            if opens_query(&raw[index..]) {
                return Some(index);
            }
            index = matching_paren(raw, index)? + 1;
        } else {
            index += character.len_utf8();
        }
    }
    None
}

/// Whether the parentheses that open `text` hold a query rather than column
/// names. `values` can name a column, so only rows after it make it a query.
fn opens_query(text: &str) -> bool {
    let mut inner = text;
    while let Some(rest) = inner.strip_prefix('(') {
        inner = skip_separators(rest);
    }
    ["select", "with", "table"]
        .into_iter()
        .any(|keyword| pattern_end(inner, 0, keyword).is_some())
        || pattern_end(inner, 0, "values")
            .is_some_and(|end| skip_separators(&inner[end..]).starts_with('('))
}

/// `source` without the parentheses around all of it.
pub(super) fn unwrapped(mut source: &str) -> &str {
    while let Some(inner) = strip_parentheses(source) {
        source = inner;
    }
    source
}

/// A source that is not a plain `VALUES` list.
pub(super) fn parse_query(source: &str) -> Result<Box<SelectStatement>, SqlError> {
    let query = pattern_end(source, 0, "table").map_or_else(
        || source.to_owned(),
        |end| format!("SELECT * FROM {}", source[end..].trim()),
    );
    let QueryStatement::Select(select) = parse_statement(&query)?.statement else {
        return Err(SqlError::new(
            "INSERT source must be a SELECT statement".into(),
        ));
    };
    // The source is below the top level of the statement, where PostgreSQL
    // runs no data-changing query.
    let changes = select.ctes.iter().any(|cte| {
        matches!(&cte.query, CteQuery::Simple(body)
            if !matches!(body.statement, QueryStatement::Select(_)))
    });
    if changes {
        return Err(SqlError::unsupported(
            "WITH clause containing a data-modifying statement must be at the top level".into(),
        ));
    }
    Ok(select)
}
