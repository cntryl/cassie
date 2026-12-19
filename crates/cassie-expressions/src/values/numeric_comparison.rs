//! Resolved primitive SQL operator inputs, independent of general value keys.

use cassie_core::types::DataType;
use cassie_sql::ast::{BinaryOp, Expr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumericComparisonDomain {
    Exact,
    Float8,
}

impl NumericComparisonDomain {
    #[must_use]
    pub fn resolve(left: &DataType, right: &DataType) -> Self {
        let integer = |data_type: &DataType| {
            matches!(
                data_type,
                DataType::SmallInt | DataType::Int | DataType::BigInt
            )
        };
        if (integer(left) && *right == DataType::Float)
            || (*left == DataType::Float && integer(right))
        {
            Self::Float8
        } else {
            Self::Exact
        }
    }
}

/// Recognizes native column equality and the binder's paired input coercions.
/// Explicit SQL casts and arbitrary value expressions retain scalar execution.
#[cfg(any(test, feature = "test-hooks"))]
#[must_use]
pub fn equality_columns<S>(expression: &Expr<S>) -> Option<(&str, &str, NumericComparisonDomain)> {
    let Expr::Binary {
        op: BinaryOp::Eq, ..
    } = expression
    else {
        return None;
    };
    join_equality_columns(expression).map(|(left, right, domain, _)| (left, right, domain))
}

/// Join-only admission: null-omitting index callers retain the Eq-only extractor.
#[must_use]
pub fn join_equality_columns<S>(
    expression: &Expr<S>,
) -> Option<(&str, &str, NumericComparisonDomain, bool)> {
    let Expr::Binary { left, op, right } = expression else {
        return None;
    };
    let nulls_equal = match op {
        BinaryOp::Eq => false,
        BinaryOp::IsNotDistinctFrom => true,
        _ => return None,
    };
    match (left.as_ref(), right.as_ref()) {
        (Expr::Column(left), Expr::Column(right)) => {
            Some((left, right, NumericComparisonDomain::Exact, nulls_equal))
        }
        (left, right) => {
            let Expr::Column(left) = cassie_sql::definition_guard::original_operand(left)? else {
                return None;
            };
            let Expr::Column(right) = cassie_sql::definition_guard::original_operand(right)? else {
                return None;
            };
            Some((left, right, NumericComparisonDomain::Float8, nulls_equal))
        }
    }
}

/// A narrow field-index candidate from the binder's paired input conversions.
/// The runtime must still verify the field's catalog type before reading keys:
/// callers can manually construct the same public AST shape for an integer field.
#[must_use]
pub fn generated_float_literal_constraint<'a, S>(
    left: &'a Expr<S>,
    op: &BinaryOp,
    right: &'a Expr<S>,
) -> Option<(&'a str, BinaryOp, f64)> {
    let left = cassie_sql::definition_guard::original_operand(left)?;
    let right = cassie_sql::definition_guard::original_operand(right)?;
    let (field, integer, op) = match (left, right) {
        (Expr::Column(field), Expr::IntegerLiteral(integer)) => (field, integer, op.clone()),
        (Expr::IntegerLiteral(integer), Expr::Column(field)) => {
            let reversed = match op {
                BinaryOp::Eq => BinaryOp::Eq,
                BinaryOp::Lt => BinaryOp::Gt,
                BinaryOp::Lte => BinaryOp::Gte,
                BinaryOp::Gt => BinaryOp::Lt,
                BinaryOp::Gte => BinaryOp::Lte,
                _ => return None,
            };
            (field, integer, reversed)
        }
        _ => return None,
    };
    matches!(
        op,
        BinaryOp::Eq | BinaryOp::Lt | BinaryOp::Lte | BinaryOp::Gt | BinaryOp::Gte
    )
    .then(|| {
        (
            field.as_str(),
            op,
            cassie_core::types::numeric::i64_to_f64(*integer),
        )
    })
}
