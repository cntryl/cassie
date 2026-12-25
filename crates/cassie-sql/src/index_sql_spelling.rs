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

    /// The key expressions rendered as SQL for diagnostic details.
    #[must_use]
    pub fn expressions_as_sql(&self) -> Vec<String> {
        self.expressions
            .iter()
            .map(|expression| expression_as_sql(expression))
            .collect()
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

fn expression_as_sql(stored: &str) -> String {
    serde_json::from_str::<Expr>(stored).map_or_else(
        |_| stored.to_string(),
        |expression| render_expression(&expression),
    )
}

fn render_expression(expression: &Expr) -> String {
    match expression {
        Expr::Column(name) => sql_column(name),
        Expr::StringLiteral(value) => format!("'{}'", value.replace('\'', "''")),
        Expr::NumberLiteral(value) => value.to_string(),
        Expr::IntegerLiteral(value) => value.to_string(),
        Expr::NumericLiteral(value) => value.clone(),
        Expr::BoolLiteral(value) => value.to_string(),
        Expr::Null => "NULL".to_string(),
        Expr::Binary { left, op, right } => format!(
            "({} {} {})",
            render_expression(left),
            binary_operator(op),
            render_expression(right)
        ),
        Expr::Cast {
            expr, data_type, ..
        } => format!("{}::{}", render_expression(expr), data_type.type_name()),
        Expr::Not { expr } => format!("(NOT {})", render_expression(expr)),
        Expr::IsNull { expr, negated } => format!(
            "({} IS{} NULL)",
            render_expression(expr),
            if *negated { " NOT" } else { "" }
        ),
        Expr::Function(function) => {
            let args = function
                .args
                .iter()
                .map(render_expression)
                .collect::<Vec<_>>()
                .join(", ");
            format!("{}({args})", function.name)
        }
        _ => serde_json::to_string(expression).unwrap_or_else(|_| stored_expression(expression)),
    }
}

fn stored_expression(expression: &Expr) -> String {
    serde_json::to_string(expression).unwrap_or_else(|_| "expression".to_string())
}

fn sql_column(name: &str) -> String {
    let simple = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    if simple {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

fn binary_operator(operation: &crate::ast::BinaryOp) -> &'static str {
    use crate::ast::BinaryOp;
    match operation {
        BinaryOp::Eq => "=",
        BinaryOp::NotEq => "<>",
        BinaryOp::Lt => "<",
        BinaryOp::Lte => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Gte => ">=",
        BinaryOp::And => "AND",
        BinaryOp::Or => "OR",
        BinaryOp::Concat | BinaryOp::ByteaConcat => "||",
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Modulo => "%",
        BinaryOp::Power => "^",
        BinaryOp::JsonbKeyExists => "?",
        BinaryOp::JsonbKeyExistsAny => "?|",
        BinaryOp::JsonbKeyExistsAll => "?&",
        BinaryOp::JsonbDeletePath => "#-",
        _ => "OPERATOR",
    }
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
