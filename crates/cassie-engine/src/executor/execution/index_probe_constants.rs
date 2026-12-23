//! The constant side of a comparison, in the form an index of the column on the
//! other side can compare.
//!
//! A typed parameter may have another type than the column. Its text then says
//! nothing about where its value belongs in the index.

use super::{Cassie, Expr, Value};
use crate::types::extended::ExtendedType;
use crate::types::{DataType, TypedValue};

/// The JSON form of a constant that is compared with `field`. `None` when an
/// index of `field` cannot compare it as SQL does.
pub(super) fn field_constant(
    cassie: &Cassie,
    collection: &str,
    field: &str,
    constant: &Expr,
    params: &[Value],
) -> Option<serde_json::Value> {
    if let Expr::Param(index) = constant {
        if let Some(Value::Typed(value)) = params.get(*index) {
            return match super::index_probe_canonicalization::probe_field_type(
                cassie, collection, field,
            ) {
                Some(data_type) => typed_constant(data_type.flattened(), value),
                None => unrelated_constant(value),
            };
        }
    }
    super::scalar_index_constraints::expr_to_json(constant, params)
}

/// The JSON form of a constant that is compared with an indexed expression.
/// The keys of numbers there depend on the type the expression has.
pub(super) fn expression_constant(constant: &Expr, params: &[Value]) -> Option<serde_json::Value> {
    if let Expr::Param(index) = constant {
        if let Some(Value::Typed(value)) = params.get(*index) {
            return unrelated_constant(value);
        }
    }
    super::scalar_index_constraints::expr_to_json(constant, params)
}

fn unrelated_constant(value: &TypedValue) -> Option<serde_json::Value> {
    (!matches!(value, TypedValue::Numeric(_) | TypedValue::Real(_))).then(|| value.to_json())
}

fn typed_constant(column: &DataType, value: &TypedValue) -> Option<serde_json::Value> {
    match (value, column) {
        (TypedValue::Real(value), column) => {
            // SQL compares a `real` with any other number as a double.
            let compares_as_double = matches!(
                column,
                DataType::SmallInt
                    | DataType::Int
                    | DataType::BigInt
                    | DataType::Float
                    | DataType::Extended(ExtendedType::Real)
            );
            compares_as_double.then(|| number(column, f64::from(*value)))?
        }
        (TypedValue::Numeric(_), DataType::Float | DataType::Extended(ExtendedType::Real)) => {
            number(column, value.text().parse().ok()?)
        }
        (TypedValue::Numeric(_), DataType::SmallInt | DataType::Int | DataType::BigInt) => {
            let text = value.text();
            if let Ok(integer) = text.parse::<i64>() {
                return Some(integer.into());
            }
            // Rounding could move a longer fraction onto an integer.
            let digits = text.bytes().filter(u8::is_ascii_digit).count();
            (digits <= f64::DIGITS as usize).then(|| number(column, text.parse().ok()?))?
        }
        (TypedValue::Numeric(_), DataType::Extended(ExtendedType::Numeric(_)))
        | (TypedValue::Date(_), DataType::Date | DataType::Timestamp)
        | (TypedValue::Timestamp(_), DataType::Timestamp)
        | (TypedValue::TimestampTz(_), DataType::Extended(ExtendedType::TimestampTz { .. })) => {
            Some(value.to_json())
        }
        (
            TypedValue::Numeric(_)
            | TypedValue::Date(_)
            | TypedValue::Timestamp(_)
            | TypedValue::TimestampTz(_),
            _,
        ) => None,
        _ => Some(value.to_json()),
    }
}

/// `value` as `column` keys it. A whole number is an integer to an integer
/// column, and its keys differ from those of doubles.
fn number(column: &DataType, value: f64) -> Option<serde_json::Value> {
    let holds_integers = matches!(
        column,
        DataType::SmallInt | DataType::Int | DataType::BigInt
    );
    if holds_integers && value.fract() == 0.0 {
        if let Ok(integer) = format!("{value:.0}").parse::<i64>() {
            return Some(integer.into());
        }
    }
    serde_json::Number::from_f64(value).map(serde_json::Value::Number)
}
