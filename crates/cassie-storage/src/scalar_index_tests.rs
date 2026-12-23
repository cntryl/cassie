use super::{
    evaluate_expression_index_values, ScalarExpressionEvaluationError, ScalarExpressionEvaluator,
    StoredRow,
};
use crate::row_blob::RowSchema;
use crate::scalar_index::expression_key;
use cassie_core::types::{ExtendedType, Schema, Value};

struct Evaluator;

impl ScalarExpressionEvaluator for Evaluator {
    type Error = &'static str;

    fn evaluate(&self, expression: &str, row: StoredRow<'_>) -> Result<Value, Self::Error> {
        match expression {
            "integer" => Ok(row.payload["n"].as_i64().map_or(Value::Null, Value::Int64)),
            "null" => Ok(Value::Null),
            "failure" => Err("evaluation failed"),
            _ => Err("unknown expression"),
        }
    }
}

fn schema() -> RowSchema {
    RowSchema::from_schema(&Schema { fields: vec![] })
}

#[test]
fn should_apply_null_uniqueness_to_typed_expression_values() {
    // Arrange
    let expressions = ["integer".to_owned(), "null".to_owned()];
    let payload = serde_json::json!({"n": 7});
    let schema = schema();
    let row = StoredRow {
        payload: &payload,
        schema: &schema,
    };

    // Act
    let distinct = evaluate_expression_index_values(&expressions, row, true, &Evaluator);
    let nulls_distinct = evaluate_expression_index_values(&expressions, row, false, &Evaluator);

    // Assert
    assert_eq!(
        distinct,
        Ok(Some(vec![serde_json::json!(7), serde_json::Value::Null]))
    );
    assert_eq!(nulls_distinct, Ok(None));
}

#[test]
fn should_preserve_typed_expression_evaluator_errors() {
    // Arrange
    let expressions = ["failure".to_owned()];
    let payload = serde_json::json!({"n": 7});
    let schema = schema();
    let row = StoredRow {
        payload: &payload,
        schema: &schema,
    };

    // Act
    let result = evaluate_expression_index_values(&expressions, row, true, &Evaluator);

    // Assert
    assert!(matches!(
        result,
        Err(ScalarExpressionEvaluationError::Evaluation(
            "evaluation failed"
        ))
    ));
}

#[test]
fn should_give_equal_values_of_a_type_one_key() {
    // Arrange
    let numeric = |text| typed(ExtendedType::Numeric(None), text);
    let interval = |text| typed(ExtendedType::Interval { typmod: -1 }, text);
    let instant = |text| typed(ExtendedType::TimestampTz { precision: None }, text);
    let pairs = [
        (numeric("1.0"), numeric("1.00")),
        (interval("24 hours"), interval("1 day")),
        (
            instant("2024-01-01 00:00:00+00"),
            instant("2024-01-01 02:00:00+02"),
        ),
    ];

    for (left, right) in pairs {
        // Act
        let keys = [left, right].map(expression_key);

        // Assert
        assert!(keys[0].is_ok());
        assert_eq!(keys[0], keys[1]);
    }
}

fn typed(kind: ExtendedType, text: &str) -> Value {
    Value::Typed(kind.parse_text(text).expect("a value of the type"))
}
