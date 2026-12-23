//! The expressions of an index with its columns named as a statement does.
//!
//! A stored definition holds exact column names. A bound statement holds the
//! reference key of each column, which has quotes around a name like `Mail`.

use std::borrow::Cow;

use crate::ast::Expr;
use crate::catalog_declarations::IndexMeta;
use crate::column_identifier::ColumnIdentifierPath;

const COLUMN: &str = "\"Column\":\"";

impl IndexMeta {
    /// The key expressions, to compare with the text of a statement's.
    #[must_use]
    pub fn expressions_in_sql(&self) -> Vec<String> {
        self.expressions
            .iter()
            .map(|expression| expression_in_sql(expression).into_owned())
            .collect()
    }

    /// The condition, to compare with the text of a statement's conditions.
    #[must_use]
    pub fn predicate_in_sql(&self) -> Option<Cow<'_, str>> {
        self.predicate.as_deref().map(expression_in_sql)
    }
}

/// `stored` with the reference key of every column. Most names are their own
/// key, so that nothing has to be decoded.
#[must_use]
pub fn expression_in_sql(stored: &str) -> Cow<'_, str> {
    let is_own_key = |name: &str| {
        name.bytes()
            .take_while(|byte| *byte != b'"')
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    };
    if stored.split(COLUMN).skip(1).all(is_own_key) {
        return Cow::Borrowed(stored);
    }
    serde_json::from_str::<Expr>(stored)
        .ok()
        .and_then(|expression| serde_json::to_string(&columns_in_sql(&expression)).ok())
        .map_or(Cow::Borrowed(stored), Cow::Owned)
}

/// `expression`, which holds exact column names, with the reference key of every
/// column.
#[must_use]
pub fn columns_in_sql<A: Clone>(expression: &Expr<A>) -> Expr<A> {
    match expression {
        Expr::Column(name) => Expr::Column(ColumnIdentifierPath::stored_field_key(name)),
        _ => expression.map_children(columns_in_sql),
    }
}

#[cfg(test)]
#[path = "index_sql_spelling_tests.rs"]
mod tests;
