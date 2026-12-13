//! Native lane kernels for integer arithmetic, text equality and literal IN
//! lists. Each reproduces the scalar evaluator's result and error for its form.

use super::{Cell, QueryError};
use crate::sql::ast::Expr;
use crate::types::integer::{self, IntegerArithmeticError};
use crate::types::temporal::{is_canonical_timestamp_text, timestamp_order_text};
use crate::types::{DataType, IntegerOperation, IntegerWidth, Value};

pub(super) fn integer_arithmetic(
    operation: IntegerOperation,
    width: IntegerWidth,
    left: Cell<'_>,
    right: Cell<'_>,
) -> Result<Cell<'static>, QueryError> {
    if is_null(left) || is_null(right) {
        return Ok(Cell::Null);
    }
    let (Some(left), Some(right)) = (integer_value(left), integer_value(right)) else {
        return Err(QueryError::General(
            "integer operator requires integer operands".into(),
        ));
    };
    integer::arithmetic(width, operation, left, right)
        .map(Cell::Integer)
        .map_err(|error| match error {
            IntegerArithmeticError::Range => QueryError::General(width.range_message().into()),
            IntegerArithmeticError::DivisionByZero => {
                QueryError::General("division by zero".into())
            }
        })
}

/// Text equality orders timestamp-shaped text by instant, as the evaluator does.
pub(super) fn text_equality(
    negated: bool,
    left: Cell<'_>,
    right: Cell<'_>,
) -> Result<Cell<'static>, QueryError> {
    if is_null(left) || is_null(right) {
        return Ok(Cell::Null);
    }
    let (Some(left), Some(right)) = (text_value(left), text_value(right)) else {
        return Err(QueryError::General(
            "native text comparison requires text operands".into(),
        ));
    };
    Ok(Cell::Boolean(text_equals(left, right) != negated))
}

/// Equality of text ordered by instant. Only canonical timestamps are
/// rewritten before comparing, and only into canonical timestamps, so
/// unequal text of which either side has another shape is never equal.
fn text_equals(left: &str, right: &str) -> bool {
    left == right
        || (is_canonical_timestamp_text(left)
            && is_canonical_timestamp_text(right)
            && timestamp_order_text(left) == timestamp_order_text(right))
}

/// A literal list holds no NULL, so a non-NULL probe is TRUE or FALSE.
pub(super) fn in_list(
    probe: Cell<'_>,
    values: &[Expr],
    negated: bool,
) -> Result<Cell<'static>, QueryError> {
    if is_null(probe) {
        return Ok(Cell::Null);
    }
    let found = if let Some(probe) = integer_value(probe) {
        values
            .iter()
            .any(|value| matches!(value, Expr::IntegerLiteral(literal) if *literal == probe))
    } else if let Some(probe) = text_value(probe) {
        values.iter().any(
            |value| matches!(value, Expr::StringLiteral(literal) if text_equals(probe, literal)),
        )
    } else {
        return Err(QueryError::General(
            "native list membership requires an integer or text operand".into(),
        ));
    };
    Ok(Cell::Boolean(found != negated))
}

pub(super) fn is_text_cell(cell: Cell<'_>) -> bool {
    text_value(cell).is_some()
}

pub(super) const fn integer_width_type(width: IntegerWidth) -> DataType {
    match width {
        IntegerWidth::I16 => DataType::SmallInt,
        IntegerWidth::I32 => DataType::Int,
        IntegerWidth::I64 => DataType::BigInt,
    }
}

fn is_null(cell: Cell<'_>) -> bool {
    matches!(cell, Cell::Null | Cell::Scalar(Value::Null))
}

fn integer_value(cell: Cell<'_>) -> Option<i64> {
    match cell {
        Cell::Integer(value) => Some(value),
        Cell::Scalar(Value::Int64(value)) => Some(*value),
        _ => None,
    }
}

fn text_value(cell: Cell<'_>) -> Option<&str> {
    match cell {
        Cell::Text(value) => Some(value),
        Cell::Scalar(Value::String(value)) => Some(value),
        _ => None,
    }
}
