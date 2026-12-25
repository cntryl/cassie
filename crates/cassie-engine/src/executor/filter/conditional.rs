//! Eager conditional comparisons over the selected existing scalar families.
use super::{EvalContext, Expr, QueryError, Value};
use crate::executor::batch::RowAccess;
use std::cmp::Ordering;

/// The binder owns an outer FLOAT cast on every numeric conditional operand.
/// Normalize that carrier without changing inner, explicitly requested casts.
pub(super) fn evaluate_argument<R: RowAccess + ?Sized>(
    name: &str,
    argument: &Expr,
    row: &R,
    context: EvalContext<'_>,
) -> Option<Result<Value, QueryError>> {
    if !matches!(name, "nullif" | "greatest" | "least") {
        return None;
    }
    let expr = cassie_sql::definition_guard::original_operand(argument)?;
    if !matches!(
        argument,
        Expr::Cast {
            data_type: crate::types::DataType::Float,
            ..
        }
    ) {
        return None;
    }
    Some(
        super::evaluate_expr_value_with_context(row, expr, context).and_then(|value| match value {
            Value::Int64(_) | Value::Float64(_) | Value::Null => Ok(promote(&value, true)),
            _ => Err(QueryError::General(
                "invalid conditional FLOAT carrier".into(),
            )),
        }),
    )
}

pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Option<Result<Value, QueryError>> {
    match name {
        "nullif" => Some(null_if(args, controls)),
        "greatest" | "least" => Some(extreme(name, args, controls)),
        _ => None,
    }
}

fn null_if(
    args: &[Value],
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<Value, QueryError> {
    let [left, right] = args else {
        return Err(QueryError::General("nullif requires exactly 2 args".into()));
    };
    let float = args.iter().any(|value| matches!(value, Value::Float64(_)));
    if matches!(left, Value::Null)
        || (!matches!(right, Value::Null) && compare(left, right, float, controls)?.is_eq())
    {
        Ok(Value::Null)
    } else {
        Ok(promote(left, float))
    }
}

fn extreme(
    name: &str,
    args: &[Value],
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<Value, QueryError> {
    if args.is_empty() {
        return Err(QueryError::General(format!(
            "{name} requires at least 1 arg"
        )));
    }
    let float = args.iter().any(|value| matches!(value, Value::Float64(_)));
    let mut winner = None;
    for value in args.iter().filter(|value| !matches!(value, Value::Null)) {
        if let Some(previous) = winner {
            let ordering = compare(value, previous, float, controls)?;
            if (name == "greatest" && ordering.is_gt()) || (name == "least" && ordering.is_lt()) {
                winner = Some(value);
            }
        } else {
            winner = Some(value);
        }
    }
    Ok(winner.map_or(Value::Null, |value| promote(value, float)))
}

fn promote(value: &Value, float: bool) -> Value {
    if float {
        if let Value::Int64(integer) = value {
            return Value::Float64(crate::types::numeric::i64_to_f64(*integer));
        }
        if let Value::Typed(typed) = value {
            if let Some(number) = typed.as_f64() {
                return Value::Float64(number);
            }
        }
    }
    value.clone()
}

fn compare(
    left: &Value,
    right: &Value,
    float: bool,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<Ordering, QueryError> {
    let numeric = if float {
        super::compare_numeric_values(&promote(left, true), &promote(right, true))
    } else {
        super::compare_numeric_values(left, right)
    };
    if let Some(ordering) = numeric {
        return Ok(ordering);
    }
    if let Some(ordering) = super::numeric_ops::compare(
        &super::scalar_from_value(left),
        &super::scalar_from_value(right),
    ) {
        return Ok(ordering);
    }
    if let (Value::Typed(left), Value::Typed(right)) = (left, right) {
        if let Some(ordering) = crate::types::extended::temporal::ops::compare(
            left,
            right,
            &super::temporal::session_of(controls),
        ) {
            return Ok(ordering);
        }
    }
    if let (Value::Array(left), Value::Array(right)) = (left, right) {
        let ordering = if let Some(controls) = controls {
            super::compare_sql_arrays_controlled(left, right, controls)?
        } else {
            super::compare_sql_arrays(left, right)
        };
        return ordering.ok_or_else(|| {
            QueryError::General("incompatible conditional array argument types".into())
        });
    }
    match (left, right) {
        (
            Value::Typed(crate::types::typed::TypedValue::Enum(left)),
            Value::Typed(crate::types::typed::TypedValue::Enum(right)),
        ) if left.descriptor().oid == right.descriptor().oid => {
            Ok(left.order_key().cmp(&right.order_key()))
        }
        (Value::Bool(left), Value::Bool(right)) => Ok(left.cmp(right)),
        (Value::String(left), Value::String(right)) => Ok(left.cmp(right)),
        (Value::Json(left), Value::Json(right)) => Ok(if left == right {
            Ordering::Equal
        } else {
            left.to_string().cmp(&right.to_string())
        }),
        (Value::Json(left), Value::String(right)) => {
            serde_json::from_str::<serde_json::Value>(right).map(|right| {
                if left == &right {
                    Ordering::Equal
                } else {
                    left.to_string().cmp(&right.to_string())
                }
            })
        }
        .map_err(|_| QueryError::General("invalid conditional JSON carrier".into())),
        (Value::String(left), Value::Json(right)) => {
            serde_json::from_str::<serde_json::Value>(left).map(|left| {
                if &left == right {
                    Ordering::Equal
                } else {
                    left.to_string().cmp(&right.to_string())
                }
            })
        }
        .map_err(|_| QueryError::General("invalid conditional JSON carrier".into())),
        _ => Err(QueryError::General(
            "incompatible conditional argument types".into(),
        )),
    }
}
