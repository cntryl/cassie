//! How the catalogs show the rule of a CHECK.

use super::{constraint_type_sql, constraint_value_sql, format_constraint_identifier};
use crate::catalog::{ConstraintCheck, ConstraintOperator, FieldConstraint};

/// The columns in the key of a constraint: those that a CHECK reads, or those of
/// its members.
pub(super) fn key_fields<'a>(members: &[&'a FieldConstraint], kind: &str) -> Vec<&'a str> {
    if let Some(key) = members.first().filter(|_| kind == "f") {
        return super::foreign_keys::fields(key);
    }
    let check = members.first().and_then(|member| member.check.as_ref());
    match check.filter(|_| kind == "c") {
        Some(check) if check.columns().len() > 1 => check.columns(),
        _ => members.iter().map(|member| member.field.as_str()).collect(),
    }
}

/// `CHECK (...)` with the rule of an expression check.
fn expression_rule(check: &ConstraintCheck) -> Option<String> {
    let expression = check
        .bound_expression
        .as_deref()
        .filter(|_| check.operator == ConstraintOperator::Expression)?;
    let rule = super::super::virtual_views_pg::format_expression(expression)?;
    Some(if rule.starts_with('(') {
        format!("CHECK ({rule})")
    } else {
        format!("CHECK (({rule}))")
    })
}

/// The text that `pg_get_constraintdef` gives.
pub(super) fn definition(check: &ConstraintCheck) -> String {
    let operator = match check.operator {
        ConstraintOperator::Eq => "=",
        ConstraintOperator::NotEq => "<>",
        ConstraintOperator::Lt => "<",
        ConstraintOperator::Lte => "<=",
        ConstraintOperator::Gt => ">",
        ConstraintOperator::Gte => ">=",
        ConstraintOperator::Like => "LIKE",
        ConstraintOperator::IsDistinctFrom => "IS DISTINCT FROM",
        ConstraintOperator::IsNotDistinctFrom => "IS NOT DISTINCT FROM",
        ConstraintOperator::Expression => return expression_rule(check).unwrap_or_default(),
    };
    let field = format_constraint_identifier(&check.field);
    let field = check.field_cast.as_ref().map_or(field.clone(), |cast| {
        format!("({field})::{}", constraint_type_sql(cast))
    });
    let value = constraint_value_sql(&check.value);
    let value = check.value_cast.as_ref().map_or(value.clone(), |cast| {
        format!("{value}::{}", constraint_type_sql(cast))
    });
    format!("CHECK (({field} {operator} {value}))")
}
