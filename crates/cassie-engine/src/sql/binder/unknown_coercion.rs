//! Coercion of untyped literals in arithmetic and assignment contexts.

use super::coalesce_results::ResultTypes;
use crate::sql::ast::{BinaryOp, CastIdentity, Expr};
use crate::types::DataType;
use cassie_runtime::CassieError;

pub(super) fn numeric_operands(
    left: &mut Expr,
    op: &BinaryOp,
    right: &mut Expr,
    types: &ResultTypes,
) {
    if !matches!(
        op,
        BinaryOp::Add
            | BinaryOp::Sub
            | BinaryOp::Mul
            | BinaryOp::Div
            | BinaryOp::Modulo
            | BinaryOp::Power
    ) {
        return;
    }
    let left_type = types.expression_type(left);
    let right_type = types.expression_type(right);
    for (literal, other) in [(left, right_type.as_ref()), (right, left_type.as_ref())] {
        if matches!(literal, Expr::StringLiteral(_)) {
            if let Some(data_type) = other.filter(|data_type| is_numeric(data_type)) {
                cast(literal, data_type.clone());
            }
        }
    }
}

pub(super) fn assignment(expression: &mut Expr, expected: &DataType, types: &ResultTypes) {
    if !matches!(expression, Expr::StringLiteral(_)) {
        return;
    }
    if matches!(
        expected.flattened(),
        DataType::Text | DataType::Varchar { .. } | DataType::Char { .. } | DataType::Name
    ) && types.expression_type(expression) == Some(DataType::Text)
    {
        return;
    }
    // An unknown array literal goes through assignment validation. Casting it
    // directly to CHAR(n)[] would silently truncate the elements first.
    if super::assignment_casts::character_array(expected) {
        cast(expression, DataType::Array(Box::new(DataType::Text)));
    } else {
        cast(expression, expected.clone());
    }
}

pub(super) fn assignment_type_error(expected: &DataType, source: &DataType) -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "42804",
        format!(
            "column is of type {} but expression is of type {}",
            super::values::pg_name(expected),
            super::values::pg_name(source)
        ),
    )
    .with_hint("You will need to rewrite or cast the expression.")
    .into()
}

fn is_numeric(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Extended(
                crate::types::extended::ExtendedType::Numeric(_)
                    | crate::types::extended::ExtendedType::Real
            )
    )
}

fn cast(expression: &mut Expr, data_type: DataType) {
    let value = std::mem::replace(expression, Expr::Null);
    *expression = Expr::Cast {
        expr: Box::new(value),
        data_type,
        source_type: Some(DataType::Text),
        identity: CastIdentity::Scalar,
    };
}
