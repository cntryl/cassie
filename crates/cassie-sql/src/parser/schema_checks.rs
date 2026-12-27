//! Selected simple field/literal CHECK predicates.
use super::super::lexical::{find_top_level_span, trim_separators};
use super::{
    parse_constant_literal, strip_parentheses, ConstraintCheck, ConstraintOperator, SqlError, Value,
};

pub(super) fn parse_check_constraint(raw: &str) -> Result<ConstraintCheck, SqlError> {
    let expression = raw.trim();
    let upper = expression.to_ascii_uppercase();
    if upper.ends_with(" NOT ENFORCED") || upper.ends_with(" ENFORCED") {
        return Err(SqlError::unsupported(
            "CHECK constraint enforcement attributes are not supported".into(),
        ));
    }
    if upper.ends_with(" NOT VALID") {
        return Err(SqlError::unsupported(
            "NOT VALID CHECK constraints are not supported".into(),
        ));
    }
    if !expression.starts_with('(') || !expression.ends_with(')') {
        return Err(SqlError::new(
            "CHECK expression must be parenthesized".to_string(),
        ));
    }
    let inner = strip_parentheses(expression)
        .ok_or_else(|| SqlError::new("invalid CHECK expression".to_string()))?
        .trim();

    crate::definition_guard::expression_sql(inner)
        .map_err(|error| SqlError::unsupported(error.to_string()))?;

    if let Some(error) = non_finite_identifier(inner) {
        return Err(error);
    }
    let simple = parse_simple_comparison(inner)
        .and_then(|(left, op, right, cast)| Some((resolve_check_field(&left)?, op, right, cast)));
    let Some(((field, field_cast), op, right, value_cast)) = simple else {
        return parse_check_expression(inner);
    };

    Ok(ConstraintCheck {
        field,
        field_cast,
        value_cast,
        operator: op,
        value: right,
        bound_expression: None,
    })
}

/// Reads a rule that is more than one column compared with one literal. It
/// belongs to the first column that it reads.
fn parse_check_expression(sql: &str) -> Result<ConstraintCheck, SqlError> {
    let expression = crate::parser::window_scope::refused("in check constraints", || {
        crate::parser::parse_expression(sql)
    })?;
    if expression.any_descendant_or_self(&mut |part| {
        matches!(
            part,
            crate::ast::Expr::Exists(_) | crate::ast::Expr::Subquery(_)
        )
    }) {
        return Err(SqlError::unsupported(
            "cannot use subquery in check constraint".into(),
        ));
    }
    let mut check = ConstraintCheck {
        field: String::new(),
        field_cast: None,
        value_cast: None,
        operator: ConstraintOperator::Expression,
        value: Value::Null,
        bound_expression: Some(Box::new(expression)),
    };
    check.field = check
        .columns()
        .first()
        .ok_or_else(|| {
            SqlError::unsupported("a CHECK constraint must read a column of its table".into())
        })?
        .to_string();
    Ok(check)
}

/// Resolves the checked column of a simple comparison, or `None` when the left
/// side is more than one column. A double-quoted identifier keeps its exact
/// spelling through the shared column identifier rules; an unquoted name keeps
/// the historical identifier-or-dotted-path check.
fn resolve_check_field(left: &str) -> Option<(String, Option<cassie_core::types::DataType>)> {
    if left.contains("::") {
        if let Ok(expression) = crate::parser::parse_expression(left) {
            let crate::ast::Expr::Cast {
                expr, data_type, ..
            } = expression
            else {
                return None;
            };
            return match *expr {
                crate::ast::Expr::Column(field) => Some((field, Some(data_type))),
                _ => None,
            };
        }
    }
    if left.starts_with('"') {
        let path = crate::column_identifier::ColumnIdentifierPath::parse_sql(left).ok()?;
        return (!path.is_qualified()).then(|| (path.lookup_key(), None));
    }
    let is_name = !left.starts_with(|c: char| c.is_ascii_digit())
        && left
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    is_name.then(|| (left.to_string(), None))
}

/// SQL reads an unquoted `NaN`, `Infinity` or `inf` (optionally signed) as a
/// column reference, so PostgreSQL rejects it with `42703`. The quoted forms
/// `'NaN'` and `'Infinity'::float8` are the way to write a non-finite bound.
fn non_finite_identifier(expression: &str) -> Option<SqlError> {
    comparison_splits(expression)
        .into_iter()
        .find_map(|(_, _, right)| {
            let word = right.trim().trim_start_matches(['+', '-']).trim();
            ["nan", "inf", "infinity"]
                .iter()
                .any(|name| word.eq_ignore_ascii_case(name))
                .then(|| {
                    SqlError::diagnostic(
                        "42703",
                        format!("column \"{}\" does not exist", word.to_ascii_lowercase()),
                    )
                })
        })
}

fn parse_simple_comparison(
    raw: &str,
) -> Option<(
    String,
    ConstraintOperator,
    Value,
    Option<cassie_core::types::DataType>,
)> {
    comparison_splits(raw)
        .into_iter()
        .find_map(|(left, kind, right)| {
            parse_cast_literal(right)
                .ok()
                .map(|(value, cast)| (left.to_string(), kind, value, cast))
        })
}

fn parse_cast_literal(
    raw: &str,
) -> Result<(Value, Option<cassie_core::types::DataType>), SqlError> {
    let mut quoted = false;
    let mut cast = None;
    let mut chars = raw.char_indices().peekable();
    while let Some((index, character)) = chars.next() {
        if character == '\'' {
            if chars.peek().is_some_and(|(_, next)| *next == '\'') {
                chars.next();
            } else {
                quoted = !quoted;
            }
        } else if character == ':' && !quoted && raw[index + 1..].starts_with(':') {
            cast = Some(index);
            break;
        }
    }
    let Some(index) = cast else {
        return parse_constant_literal(raw).map(|value| (value, None));
    };
    let value = raw[..index].trim();
    let target = raw[index + 2..].trim();
    Ok((
        parse_constant_literal(value)?,
        Some(super::parse_data_type(target)?),
    ))
}

/// Every way `raw` splits at one top-level comparison operator, matching
/// overlapping symbols longest-first. The shared scanner skips strings,
/// delimited identifiers, comments, and nested expressions.
fn comparison_splits(raw: &str) -> Vec<(&str, ConstraintOperator, &str)> {
    let candidates = [
        (
            "is not distinct from",
            ConstraintOperator::IsNotDistinctFrom,
        ),
        ("is distinct from", ConstraintOperator::IsDistinctFrom),
        ("<=", ConstraintOperator::Lte),
        (">=", ConstraintOperator::Gte),
        ("<>", ConstraintOperator::NotEq),
        ("!=", ConstraintOperator::NotEq),
        ("like", ConstraintOperator::Like),
        ("<", ConstraintOperator::Lt),
        (">", ConstraintOperator::Gt),
        ("=", ConstraintOperator::Eq),
    ];
    candidates
        .into_iter()
        .filter_map(|(operator, kind)| {
            let (start, end) = find_top_level_span(raw, 0, operator)?;
            let left = trim_separators(&raw[..start]);
            (!left.is_empty()).then(|| (left, kind, trim_separators(&raw[end..])))
        })
        .collect()
}
