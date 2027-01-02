//! Selected scalar binary kernels.
use super::{
    arithmetic_number, cast_to_text, checked_math_result, comparison_result, eq_value, integers,
    like_match, ordered_cmp, unsupported_arithmetic, vector_distance, BinaryOp, QueryError,
    ScalarValue,
};

pub(super) fn binary_scalar_with_controls(
    left: &ScalarValue,
    op: &BinaryOp,
    right: &ScalarValue,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    binary_scalar_with_resources(left, op, right, controls, None)
}

pub(super) fn binary_scalar_with_resources(
    left: &ScalarValue,
    op: &BinaryOp,
    right: &ScalarValue,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
    memory: Option<&super::EvaluationMemory>,
) -> Result<ScalarValue, QueryError> {
    if let Some(result) = super::json_path_operator::evaluate(left, op, right, controls) {
        return result;
    }
    if let (BinaryOp::JsonbCompare { comparison }, Some(controls)) = (op, controls) {
        if matches!(
            left,
            ScalarValue::Null | ScalarValue::Str(_) | ScalarValue::Json(_)
        ) && matches!(
            right,
            ScalarValue::Null | ScalarValue::Str(_) | ScalarValue::Json(_)
        ) {
            return super::json_order::evaluate_controlled(left, *comparison, right, controls);
        }
    }
    if matches!(
        op,
        BinaryOp::JsonbKeyExists | BinaryOp::JsonbKeyExistsAny | BinaryOp::JsonbKeyExistsAll
    ) {
        if let Some(controls) = controls {
            if let Some(result) =
                super::json_key_exists::evaluate_controlled(left, op, right, controls)?
            {
                return Ok(result);
            }
        }
    }
    if super::json_containment::handles(op)
        && (matches!(left, ScalarValue::Json(_)) || matches!(right, ScalarValue::Json(_)))
    {
        return super::json_containment::evaluate_with_controls(op, left, right, controls);
    }
    if let Some(result) =
        super::numeric_ops::arithmetic_with_resources(left, op, right, controls, memory)
    {
        return result;
    }
    if let BinaryOp::Quantified { comparison, all } = op {
        return super::quantified_array::evaluate(left, comparison, *all, right, controls);
    }
    if let (ScalarValue::Typed(left_record), ScalarValue::Typed(right_record)) = (left, right) {
        if left_record.as_record().is_some() && right_record.as_record().is_some() {
            if let Some(result) = super::extended_ops::binary(left, op, right, controls) {
                return result;
            }
        }
    }
    binary_scalar(left, op, right, controls)
}

/// The scalar kernels. `controls` give a comparison of dates and times the
/// statement's session.
pub(super) fn binary_scalar(
    left: &ScalarValue,
    op: &BinaryOp,
    right: &ScalarValue,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    if let Some(result) = super::array_operators::evaluate(left, op, right, controls) {
        return result;
    }
    if let Some(result) = super::json_path_operator::evaluate(left, op, right, None) {
        return result;
    }
    if let Some(result) = json_operator(left, op, right) {
        return result;
    }
    if let Some(result) = super::extended_ops::binary(left, op, right, None) {
        return result;
    }
    if let Some(result) = super::numeric_ops::arithmetic(left, op, right) {
        return result;
    }
    let ordered = |test: fn(std::cmp::Ordering) -> bool| {
        comparison_result(ordered_cmp(left, right, controls, test))
    };
    let result = match op {
        BinaryOp::Quantified { comparison, all } => {
            super::quantified_array::evaluate(left, comparison, *all, right, controls)?
        }
        BinaryOp::JsonbCompare { comparison } => return super::json_order::evaluate(left, *comparison, right),
        BinaryOp::Typed { .. } => {
            return Err(cassie_runtime::CassieError::Execution(
                "operator does not exist for these operand types".into(),
            )
            .into())
        }
        BinaryOp::JsonbKeyExists
        | BinaryOp::JsonbKeyExistsAny
        | BinaryOp::JsonbKeyExistsAll => super::json_key_exists::evaluate(left, op, right)?,
        BinaryOp::JsonPathExists | BinaryOp::JsonPathMatch => {
            unreachable!("JSONPATH operators are evaluated before the generic dispatch")
        }
        BinaryOp::JsonbDeletePath => super::json_delete::delete_path(left, right)?,
        BinaryOp::JsonExtract { path, as_text, jsonb } => {
            super::json_extract::evaluate(left, right, *path, *as_text, *jsonb)?
        }
        BinaryOp::ByteaConcat => super::bytea_casts::concatenate(left, right)?,
        BinaryOp::Concat => concatenate_text(left, right, controls),
        BinaryOp::And => left
            .predicate_result()?
            .and(right.predicate_result()?)
            .into_scalar(),
        BinaryOp::Or => left
            .predicate_result()?
            .or(right.predicate_result()?)
            .into_scalar(),
        BinaryOp::Eq => comparison_result(eq_value(left, right, controls)),
        BinaryOp::IsDistinctFrom | BinaryOp::IsNotDistinctFrom => {
            null_safe_comparison(left, op, right, controls)?
        }
        BinaryOp::NotEq => comparison_result(eq_value(left, right, controls).map(|equal| !equal)),
        BinaryOp::Lt => ordered(std::cmp::Ordering::is_lt),
        BinaryOp::Lte => ordered(std::cmp::Ordering::is_le),
        BinaryOp::Gt => ordered(std::cmp::Ordering::is_gt),
        BinaryOp::Gte => ordered(std::cmp::Ordering::is_ge),
        BinaryOp::Like => comparison_result(like_match(left.as_str(), right.as_str())?),
        BinaryOp::Integer { operation, width } => {
            integers::arithmetic(left, *operation, *width, right)?
        }
        BinaryOp::Add => checked_math_result("+", left, right, i64::checked_add, |a, b| a + b)?,
        BinaryOp::Sub => checked_math_result("-", left, right, i64::checked_sub, |a, b| a - b)?,
        BinaryOp::Mul => checked_math_result("*", left, right, i64::checked_mul, |a, b| a * b)?,
        BinaryOp::Power => power(left, right)?,
        BinaryOp::Bitwise { .. }
            if matches!(left, ScalarValue::Null) || matches!(right, ScalarValue::Null) =>
        {
            ScalarValue::Null
        }
        BinaryOp::Bitwise { .. } => return Err(cassie_runtime::CassieError::Unsupported("bitwise operator requires resolved existing integer operands".into()).into()),
        BinaryOp::Modulo => return Err(cassie_runtime::CassieError::Unsupported("remainder requires selected existing integer operands; NUMERIC remains pending under #793/#812".into()).into()),
        BinaryOp::Div => divide(left, right)?,
        BinaryOp::PgvectorCosine | BinaryOp::PgvectorL2 | BinaryOp::PgvectorDot => {
            if matches!(left, ScalarValue::Null) || matches!(right, ScalarValue::Null) {
                ScalarValue::Null
            } else {
                ScalarValue::Float(vector_distance(op, left, right)?)
            }
        }
    };
    Ok(result)
}

/// `||` casts each side to text. A record is written in the styles of the
/// session.
fn concatenate_text(
    left: &ScalarValue,
    right: &ScalarValue,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> ScalarValue {
    let text = |value: &ScalarValue| {
        super::composite_cast::session_text(value, controls)
            .or_else(|| super::text_output::netmask_text(value))
            .or_else(|| cast_to_text(value))
    };
    match (text(left), text(right)) {
        (Some(mut left), Some(right)) => {
            left.push_str(&right);
            ScalarValue::Str(left)
        }
        _ => ScalarValue::Null,
    }
}

/// Integer operands divide with truncation toward zero, as in PostgreSQL;
/// `i64::MIN / -1` is the one overflowing quotient.
fn divide(left: &ScalarValue, right: &ScalarValue) -> Result<ScalarValue, QueryError> {
    if matches!(left, ScalarValue::Null) || matches!(right, ScalarValue::Null) {
        return Ok(ScalarValue::Null);
    }
    if arithmetic_number(left).is_none() || arithmetic_number(right).is_none() {
        return Err(unsupported_arithmetic("/"));
    }
    if right.to_f64().is_some_and(|value| value == 0.0)
        && left.to_f64().is_some_and(|value| !value.is_nan())
    {
        return Err(QueryError::General("division by zero".to_string()));
    }
    checked_math_result("/", left, right, i64::checked_div, |a, b| a / b)
}

fn null_safe_comparison(
    left: &ScalarValue,
    op: &BinaryOp,
    right: &ScalarValue,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    let equal = match (left, right) {
        (ScalarValue::Null, ScalarValue::Null) => true,
        (ScalarValue::Null, _) | (_, ScalarValue::Null) => false,
        _ => eq_value(left, right, controls).ok_or_else(|| {
            QueryError::General("incompatible null-safe comparison operands".to_string())
        })?,
    };
    Ok(ScalarValue::Bool(
        if matches!(op, BinaryOp::IsNotDistinctFrom) {
            equal
        } else {
            !equal
        },
    ))
}

fn power(left: &ScalarValue, right: &ScalarValue) -> Result<ScalarValue, QueryError> {
    if matches!(left, ScalarValue::Null) || matches!(right, ScalarValue::Null) {
        return Ok(ScalarValue::Null);
    }
    let operand = |value: &ScalarValue| match value {
        ScalarValue::Str(text) => crate::types::float_input::parse(text)
            .map_err(|error| QueryError::Cassie(cassie_runtime::CassieError::FloatInput(error))),
        _ => value
            .to_f64()
            .ok_or_else(|| QueryError::General("power requires numeric inputs".into())),
    };
    let left = operand(left)?;
    let right = operand(right)?;
    Ok(ScalarValue::Float(super::functions::math::power(
        left, right,
    )?))
}

fn json_operator(
    left: &ScalarValue,
    op: &BinaryOp,
    right: &ScalarValue,
) -> Option<Result<ScalarValue, QueryError>> {
    let has_json = matches!(left, ScalarValue::Json(_)) || matches!(right, ScalarValue::Json(_));
    if *op == BinaryOp::Concat && has_json {
        return Some(super::json_concat::concatenate(left, right));
    }
    if super::json_containment::handles(op) && has_json {
        return Some(super::json_containment::evaluate(op, left, right));
    }
    if matches!(op, BinaryOp::Sub) && matches!(left, ScalarValue::Json(_)) {
        return Some(super::json_delete::delete_operator(left, right));
    }
    None
}
