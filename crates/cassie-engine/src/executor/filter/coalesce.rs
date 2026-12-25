//! Promote only the selected COALESCE integer carrier in its bound FLOAT domain.
use super::{
    eval_scalar_with_context, scalar_from_value, EvalContext, FunctionCall, QueryError, RowAccess,
    ScalarValue, Value,
};

pub(super) fn normalize_selected(value: Value, function: &FunctionCall) -> Value {
    match value {
        Value::Int64(integer) if cassie_binder::conditional::has_float_domain(function) => {
            Value::Float64(crate::types::numeric::i64_to_f64(integer))
        }
        // Existing FLOAT carriers preserve nonfinite values and signed zero.
        // Explicit user casts have already run and retain their error behavior.
        value => value,
    }
}

/// `COALESCE` for an expression that reads its result. A JSON document stays one,
/// where the plain value of the function would be its text.
pub(super) fn json_argument<R: RowAccess + ?Sized>(
    function: &FunctionCall,
    row: &R,
    context: EvalContext<'_>,
) -> Option<Result<ScalarValue, QueryError>> {
    if !function.name.eq_ignore_ascii_case("coalesce") || function.args.is_empty() {
        return None;
    }
    for argument in &function.args {
        match eval_scalar_with_context(row, argument, context) {
            Ok(ScalarValue::Null) => {}
            Ok(document @ ScalarValue::Json(_)) => return Some(Ok(document)),
            Ok(value) => {
                let value = normalize_selected(value.into_value(), function);
                return Some(Ok(scalar_from_value(&value)));
            }
            Err(error) => return Some(Err(error)),
        }
    }
    Some(Ok(ScalarValue::Null))
}
