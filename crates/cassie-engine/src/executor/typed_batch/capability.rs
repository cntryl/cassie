//! One operation/type decision shared by planning eligibility and runtime dispatch.
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::{DataType, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Capability {
    NativeTyped,
    BoundedScalarExpression,
    ExistingUnsupported,
}

/// The finite typed hash join key domain uses shared numeric equality.
pub(crate) fn join_keys(left: &DataType, right: &DataType) -> Capability {
    let numeric = |data_type: &DataType| {
        matches!(
            data_type,
            DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Null
        )
    };
    if (numeric(left) && numeric(right))
        || (matches!(left, DataType::Boolean | DataType::Null)
            && matches!(right, DataType::Boolean | DataType::Null))
    {
        Capability::NativeTyped
    } else {
        Capability::BoundedScalarExpression
    }
}

pub(crate) fn expression(
    expr: &Expr,
    schema: &[(String, DataType)],
    params: &[Value],
) -> Capability {
    match expr {
        Expr::Column(_)
        | Expr::Param(_)
        | Expr::IntegerLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::StringLiteral(_)
        | Expr::Null => Capability::NativeTyped,
        Expr::IsNull { expr, .. } | Expr::TruthTest { expr, .. } | Expr::Not { expr } => {
            expression(expr, schema, params)
        }
        Expr::Binary { left, op, right } => {
            if is_comparison(op) && date_cast_comparison(left, right, schema) {
                return Capability::NativeTyped;
            }
            if expression(left, schema, params) != Capability::NativeTyped
                || expression(right, schema, params) != Capability::NativeTyped
            {
                return Capability::BoundedScalarExpression;
            }
            match op {
                BinaryOp::Integer { .. }
                    if integer_type(left, schema, params)
                        && integer_type(right, schema, params) =>
                {
                    Capability::NativeTyped
                }
                BinaryOp::Eq | BinaryOp::NotEq
                    if text_type(left, schema, params) && text_type(right, schema, params) =>
                {
                    Capability::NativeTyped
                }
                // A constant operand is pruned by the scalar evaluator before
                // either side runs, which can skip an erroring operand.
                BinaryOp::And | BinaryOp::Or
                    if boolean_type(left, schema, params)
                        && boolean_type(right, schema, params)
                        && reads_column(left)
                        && reads_column(right) =>
                {
                    Capability::NativeTyped
                }
                BinaryOp::Eq
                | BinaryOp::NotEq
                | BinaryOp::IsDistinctFrom
                | BinaryOp::IsNotDistinctFrom
                | BinaryOp::Lt
                | BinaryOp::Lte
                | BinaryOp::Gt
                | BinaryOp::Gte
                    if (numeric_type(left, schema, params)
                        && numeric_type(right, schema, params))
                        || date_comparison(left, right, schema, params) =>
                {
                    Capability::NativeTyped
                }
                _ => Capability::BoundedScalarExpression,
            }
        }
        Expr::Case {
            operand: None,
            branches,
            else_expr,
        } => {
            let conditions = branches.iter().all(|(condition, _)| {
                expression(condition, schema, params) == Capability::NativeTyped
                    && boolean_type(condition, schema, params)
            });
            let values = branches
                .iter()
                .map(|(_, value)| value)
                .chain(else_expr.as_deref())
                .all(|value| {
                    expression(value, schema, params) == Capability::NativeTyped
                        && integer_type(value, schema, params)
                });
            if conditions && values {
                Capability::NativeTyped
            } else {
                Capability::BoundedScalarExpression
            }
        }
        Expr::InList { expr, values, .. }
            if expression(expr, schema, params) == Capability::NativeTyped
                && ((integer_type(expr, schema, params)
                    && values
                        .iter()
                        .all(|value| matches!(value, Expr::IntegerLiteral(_))))
                    || (text_type(expr, schema, params)
                        && values
                            .iter()
                            .all(|value| matches!(value, Expr::StringLiteral(_))))) =>
        {
            Capability::NativeTyped
        }
        Expr::Exists(_) | Expr::Subquery(_) => Capability::ExistingUnsupported,
        _ => Capability::BoundedScalarExpression,
    }
}

fn reads_column(expr: &Expr) -> bool {
    expr.any_descendant_or_self(&mut |node| matches!(node, Expr::Column(_)))
}

fn integer_type(expr: &Expr, schema: &[(String, DataType)], params: &[Value]) -> bool {
    matches!(
        operand_type(expr, schema, params),
        Some(DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Null)
    )
}

/// Only TEXT columns and literals: other string types carry their own equality.
fn text_type(expr: &Expr, schema: &[(String, DataType)], params: &[Value]) -> bool {
    matches!(expr, Expr::StringLiteral(_))
        || matches!(expr, Expr::Column(_))
            && operand_type(expr, schema, params) == Some(DataType::Text)
}

fn operand_type(expr: &Expr, schema: &[(String, DataType)], params: &[Value]) -> Option<DataType> {
    match expr {
        Expr::Column(name) => schema
            .iter()
            .find(|(column, _)| column == name)
            .map(|(_, data_type)| data_type.clone()),
        Expr::IntegerLiteral(_) => Some(DataType::BigInt),
        Expr::Binary {
            op: BinaryOp::Integer { width, .. },
            ..
        } => Some(super::native_scalar::integer_width_type(*width)),
        Expr::Case {
            operand: None,
            branches,
            else_expr,
        } => branches
            .iter()
            .map(|(_, value)| value)
            .chain(else_expr.as_deref())
            .filter_map(|value| operand_type(value, schema, params))
            .find(|data_type| *data_type != DataType::Null)
            .or(Some(DataType::Null)),
        Expr::NumberLiteral(_) => Some(DataType::Float),
        Expr::Null => Some(DataType::Null),
        Expr::Param(index) => match params.get(*index) {
            Some(Value::Int64(_)) => Some(DataType::BigInt),
            Some(Value::Float64(_)) => Some(DataType::Float),
            Some(Value::Bool(_)) => Some(DataType::Boolean),
            Some(Value::Typed(value)) => Some(value.extended_data_type()),
            Some(Value::Null) | None => Some(DataType::Null),
            _ => None,
        },
        Expr::BoolLiteral(_)
        | Expr::InList { .. }
        | Expr::Not { .. }
        | Expr::IsNull { .. }
        | Expr::TruthTest { .. }
        | Expr::Binary {
            op:
                BinaryOp::And
                | BinaryOp::Or
                | BinaryOp::Eq
                | BinaryOp::NotEq
                | BinaryOp::IsDistinctFrom
                | BinaryOp::IsNotDistinctFrom
                | BinaryOp::Lt
                | BinaryOp::Lte
                | BinaryOp::Gt
                | BinaryOp::Gte,
            ..
        } => Some(DataType::Boolean),
        _ => None,
    }
}

fn numeric_type(expr: &Expr, schema: &[(String, DataType)], params: &[Value]) -> bool {
    matches!(
        operand_type(expr, schema, params),
        Some(
            DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Null
        )
    )
}

fn date_comparison(
    left: &Expr,
    right: &Expr,
    schema: &[(String, DataType)],
    params: &[Value],
) -> bool {
    let left_date = operand_type(left, schema, params)
        .as_ref()
        .is_some_and(is_date_type);
    let right_date = operand_type(right, schema, params)
        .as_ref()
        .is_some_and(is_date_type);
    if left_date && right_date {
        return true;
    }
    if (left_date && operand_type(right, schema, params) == Some(DataType::Null))
        || (right_date && operand_type(left, schema, params) == Some(DataType::Null))
    {
        return true;
    }
    date_literal_pair(left, right, schema).is_some_and(|(_, text)| {
        crate::types::temporal::canonical_date(text).is_ok_and(|canonical| canonical == text)
    })
}

pub(crate) fn date_literal_pair<'a>(
    left: &'a Expr,
    right: &'a Expr,
    schema: &[(String, DataType)],
) -> Option<(&'a Expr, &'a str)> {
    // The binder canonicalizes only a direct DATE-column/string-literal pair.
    // `date_comparison` admits the pair only when that canonical form is stable.
    // A typed `DATE '...'` literal is the same constant, resolved once per batch.
    let literal = if date_column(left, schema) {
        right
    } else if date_column(right, schema) {
        left
    } else {
        return None;
    };
    literal_date_text(literal).map(|text| (literal, text))
}

fn literal_date_text(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::StringLiteral(text) => Some(text),
        Expr::Cast {
            expr, data_type, ..
        } if is_date_type(data_type) => match expr.as_ref() {
            Expr::StringLiteral(text) => Some(text),
            _ => None,
        },
        _ => None,
    }
}

fn date_cast_comparison(left: &Expr, right: &Expr, schema: &[(String, DataType)]) -> bool {
    date_literal_pair(left, right, schema).is_some_and(|(literal, text)| {
        matches!(literal, Expr::Cast { .. })
            && crate::types::temporal::canonical_date(text).is_ok_and(|canonical| canonical == text)
    })
}

const fn is_comparison(op: &BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::IsDistinctFrom
            | BinaryOp::IsNotDistinctFrom
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
    )
}

fn is_date_type(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Date | DataType::Extended(crate::types::extended::ExtendedType::Date)
    )
}

fn date_column(expr: &Expr, schema: &[(String, DataType)]) -> bool {
    let Expr::Column(name) = expr else {
        return false;
    };
    schema
        .iter()
        .any(|(column, data_type)| column == name && matches!(data_type, DataType::Date))
}

fn boolean_type(expr: &Expr, schema: &[(String, DataType)], params: &[Value]) -> bool {
    matches!(
        operand_type(expr, schema, params),
        Some(DataType::Boolean | DataType::Null)
    )
}
