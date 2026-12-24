//! The clauses written after a query in parentheses, which that query takes as
//! its own: `(SELECT v FROM t LIMIT 2) ORDER BY v` sorts before it limits.

use super::{
    find_set_operation, graph_table_wildcard_columns, parse_global_result_clauses,
    parse_select_statement, CommonTableExpression, ParsedStatement, QueryStatement,
    SelectStatement, SqlError,
};
use crate::parser::lexical;
use crate::parser::order_ordinals::{resolve_order_ordinals, validate_set_order_ordinals};

/// Each pair of parentheses adds one of only three clauses, so deeper nesting
/// than this is never needed.
const MAX_NESTING: usize = 32;

/// Splits `(query) ORDER BY ...` into the query, parentheses included, and the
/// clauses after it. A set operation reads its clauses on its own.
pub(super) fn split(sql: &str) -> Option<(&str, &str)> {
    if !sql.starts_with('(') || find_set_operation(sql).is_some() {
        return None;
    }
    let close = lexical::matching_paren(sql, 0)?;
    let clauses = lexical::trim_separators(&sql[close + 1..]);
    ["order", "limit", "offset", "fetch"]
        .iter()
        .any(|keyword| lexical::pattern_end(clauses, 0, keyword).is_some())
        .then(|| (&sql[..=close], clauses))
}

/// Parses `sql`, which is `query` followed by `clauses`.
pub(super) fn parse(
    sql: &str,
    (query, clauses): (&str, &str),
    withs: Vec<CommonTableExpression>,
    recursive: bool,
) -> Result<ParsedStatement, SqlError> {
    if opening_parentheses(query) > MAX_NESTING {
        return Err(SqlError::resource_limit(format!(
            "query nesting exceeds {MAX_NESTING} levels"
        )));
    }
    let mut parsed = parse_select_statement(query, withs, recursive)?;
    let QueryStatement::Select(select) = &mut parsed.statement else {
        return Err(SqlError::syntax(
            "only a query can stand in parentheses".into(),
        ));
    };
    apply(select, clauses)?;
    parsed.raw_sql = sql.to_string();
    Ok(parsed)
}

/// Gives `select` the clauses written after its parentheses. It may have none
/// of the same kind already.
fn apply(select: &mut SelectStatement, clauses: &str) -> Result<(), SqlError> {
    let (order, limit, offset) = parse_global_result_clauses(clauses)?;
    for (clause, repeated) in [
        ("ORDER BY", !order.is_empty() && !select.order.is_empty()),
        ("OFFSET", offset.is_some() && select.offset.is_some()),
        ("LIMIT", limit.is_some() && select.limit.is_some()),
    ] {
        if repeated {
            return Err(SqlError::diagnostic(
                "42601",
                format!("multiple {clause} clauses not allowed"),
            ));
        }
    }
    if !order.is_empty() {
        select.order = if select.set.is_some() {
            validate_set_order_ordinals(&order, &select.projection)?;
            order
        } else {
            let wildcard_columns = graph_table_wildcard_columns(&select.source);
            resolve_order_ordinals(order, &select.projection, &wildcard_columns)?
        };
    }
    select.limit = limit.or(select.limit.take());
    select.offset = offset.or(select.offset.take());
    Ok(())
}

/// The number of parentheses that open `sql`, one right after another.
fn opening_parentheses(mut sql: &str) -> usize {
    let mut count = 0;
    while let Some(rest) = sql.strip_prefix('(') {
        count += 1;
        sql = lexical::trim_separators(rest);
    }
    count
}
