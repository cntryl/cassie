//! Date and decimal constants of a filter, read once for all of its rows.
//!
//! Such a constant is text in the expression. Reading it costs more than the
//! comparison with a column, so a filter passes the value as one more parameter.
use super::super::{constants, EvalContext, Expr, QueryError, ScalarValue, Value};
use crate::sql::ast::BinaryOp;
use crate::types::TypedValue;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::memory::retained::value_clone_bytes;

/// A filter with its constants moved into the parameters.
pub(super) struct Fixed {
    pub(super) expression: Expr,
    pub(super) params: Vec<Value>,
    _memory: QueryMemoryReservation,
}

/// The same filter with fixed constants, when it compares columns with any.
/// Other terms keep their constants, because these decide which terms are read.
pub(super) fn fix(
    expression: &Expr,
    context: EvalContext<'_>,
    controls: &QueryExecutionControls,
) -> Result<Option<Fixed>, QueryError> {
    let given = context.params.len();
    let mut values = Vec::new();
    let fixed = terms(expression, context, &mut values);
    // A parameter without a value has to stay without one, and the body of a user
    // function can hold such a parameter too.
    let reads_other_params = expression.any_descendant_or_self(&mut |expr| match expr {
        Expr::Param(index) => *index >= given,
        Expr::Function(function) => is_user_function(&function.name, context),
        _ => false,
    });
    if values.is_empty() || reads_other_params {
        return Ok(None);
    }
    let mut memory = controls.reserve_query_memory(0)?;
    for value in context.params.iter().chain(&values) {
        memory.try_grow(value_clone_bytes(value)?)?;
    }
    let mut params = context.params.to_vec();
    params.append(&mut values);
    Ok(Some(Fixed {
        expression: fixed,
        params,
        _memory: memory,
    }))
}

fn terms(expression: &Expr, context: EvalContext<'_>, values: &mut Vec<Value>) -> Expr {
    match expression {
        Expr::Binary {
            op: BinaryOp::And | BinaryOp::Or,
            ..
        } => expression.map_children(|child| terms(child, context, values)),
        Expr::Binary { left, op, right }
            if compares(op) && (is_column(left) || is_column(right)) =>
        {
            expression.map_children(|side| constant(side, context, values))
        }
        Expr::Between {
            expr,
            symmetric: false,
            ..
        } if is_column(expr) => expression.map_children(|side| constant(side, context, values)),
        _ => expression.clone(),
    }
}

/// A parameter for `side`, when it is a constant that is stored as a date, a
/// time stamp or a decimal. One that cannot be read fails where it did before.
fn constant(side: &Expr, context: EvalContext<'_>, values: &mut Vec<Value>) -> Expr {
    if is_column(side) || matches!(side, Expr::Param(_)) {
        return side.clone();
    }
    let row: Vec<(crate::types::ColumnName, Value)> = Vec::new();
    match constants::value(side, &row, context) {
        Ok(Some(ScalarValue::Typed(
            value @ (TypedValue::Date(_) | TypedValue::Timestamp(_) | TypedValue::Numeric(_)),
        ))) => {
            values.push(Value::Typed(value));
            Expr::Param(context.params.len() + values.len() - 1)
        }
        _ => side.clone(),
    }
}

fn is_user_function(name: &str, context: EvalContext<'_>) -> bool {
    context.user_functions.contains_key(name)
        || context
            .user_functions
            .contains_key(&name.to_ascii_lowercase())
}

fn is_column(expr: &Expr) -> bool {
    matches!(expr, Expr::Column(_))
}

fn compares(op: &BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Gt
            | BinaryOp::Gte
            | BinaryOp::Lt
            | BinaryOp::Lte
    )
}

#[cfg(test)]
#[path = "fixed_constants_tests.rs"]
mod tests;
