//! Typed evaluator boundary for persisted scalar expression indexes.

use cassie_core::types::extended::index_key;
use cassie_core::types::stored_text::stored_element;
use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;

use crate::row_blob::RowSchema;

/// The stored row that an index key or an index condition is computed from.
/// The evaluator types its values, so that they are those a query sees.
#[derive(Debug, Clone, Copy)]
pub struct StoredRow<'a> {
    pub payload: &'a serde_json::Value,
    pub schema: &'a RowSchema,
}

/// Evaluates one stored scalar-index expression against a stored row.
pub trait ScalarExpressionEvaluator {
    /// The evaluator's owning-layer error type.
    type Error;

    /// Identifies the declared type before an evaluated SQL NULL is erased.
    /// # Errors
    /// Returns the owning-layer type-inference error.
    fn is_jsonb(&self, _raw: &str, _schema: &RowSchema) -> Result<bool, Self::Error> {
        Ok(false)
    }

    /// Evaluates the serialized expression without exposing its syntax here.
    /// # Errors
    /// Returns the evaluator error or reports that a value cannot be represented as a scalar index key.
    fn evaluate(&self, stored_expression: &str, row: StoredRow<'_>) -> Result<Value, Self::Error>;
}

/// Preserves either the engine evaluator failure or a storage-key conversion failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScalarExpressionEvaluationError<E> {
    /// The engine-owned evaluator rejected or failed to evaluate the expression.
    Evaluation(E),
    /// The evaluated value cannot be represented as the persisted JSON key component.
    UnsupportedValue(String),
}

/// Evaluates stored expressions and applies the scalar-index NULL uniqueness policy.
/// # Errors
/// Returns the evaluator error or reports that a value cannot be represented as a scalar index key.
pub fn evaluate_expression_index_values<Evaluator>(
    expressions: &[String],
    row: StoredRow<'_>,
    nulls_not_distinct: bool,
    evaluator: &Evaluator,
) -> Result<Option<Vec<serde_json::Value>>, ScalarExpressionEvaluationError<Evaluator::Error>>
where
    Evaluator: ScalarExpressionEvaluator,
{
    evaluate_expression_index_values_with(
        expressions,
        row,
        nulls_not_distinct,
        evaluator,
        |_, value| expression_key(value).map_err(ScalarExpressionEvaluationError::UnsupportedValue),
    )
}

pub(crate) fn evaluate_expression_index_values_with<Evaluator>(
    expressions: &[String],
    row: StoredRow<'_>,
    nulls_not_distinct: bool,
    evaluator: &Evaluator,
    mut convert: impl FnMut(
        &str,
        Value,
    ) -> Result<
        serde_json::Value,
        ScalarExpressionEvaluationError<Evaluator::Error>,
    >,
) -> Result<Option<Vec<serde_json::Value>>, ScalarExpressionEvaluationError<Evaluator::Error>>
where
    Evaluator: ScalarExpressionEvaluator,
{
    let mut values = Vec::with_capacity(expressions.len());
    for expression in expressions {
        let value = evaluator
            .evaluate(expression, row)
            .map_err(ScalarExpressionEvaluationError::Evaluation)?;
        if matches!(value, Value::Null) && !nulls_not_distinct {
            return Ok(None);
        }
        values.push(convert(expression, value)?);
    }
    Ok(Some(values))
}

/// The key form of an evaluated value. A value keys as it does in an index on a
/// plain column of its type, so equal values share a key.
pub(crate) fn expression_key(value: Value) -> Result<serde_json::Value, String> {
    let carrier: fn(&serde_json::Value) -> Option<serde_json::Value> = match &value {
        Value::Typed(TypedValue::Numeric(_)) => index_key::numeric_index_carrier,
        Value::Typed(TypedValue::Real(_)) => index_key::real_stored_index_carrier,
        Value::Typed(TypedValue::Interval(_)) => index_key::interval_index_carrier,
        Value::Typed(
            TypedValue::Date(_) | TypedValue::Timestamp(_) | TypedValue::TimestampTz(_),
        ) => index_key::date_index_carrier,
        _ => |_| None,
    };
    let stored = value_to_json(stored_element(value))?;
    Ok(carrier(&stored).unwrap_or(stored))
}

pub(crate) fn value_to_json(value: Value) -> Result<serde_json::Value, String> {
    match value {
        Value::Null => Ok(serde_json::Value::Null),
        Value::Bool(value) => Ok(serde_json::Value::Bool(value)),
        Value::Int64(value) => Ok(serde_json::Value::Number(value.into())),
        Value::Float64(value) => serde_json::Number::from_f64(value)
            .map(serde_json::Value::Number)
            .ok_or_else(unsupported_non_finite_value),
        Value::String(value) => Ok(serde_json::Value::String(value)),
        Value::Array(value) => Ok(value.to_storage_json()),
        Value::Typed(value) => Ok(value.to_json()),
        Value::Vector(value) => value
            .values
            .into_iter()
            .map(|value| {
                serde_json::Number::from_f64(f64::from(value))
                    .map(serde_json::Value::Number)
                    .ok_or_else(unsupported_non_finite_value)
            })
            .collect::<Result<_, _>>()
            .map(serde_json::Value::Array),
        Value::Json(value) => Ok(value),
    }
}

fn unsupported_non_finite_value() -> String {
    "non-finite scalar index expression values are not supported".to_owned()
}
