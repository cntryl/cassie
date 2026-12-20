use super::{evaluate, evaluate_controlled, BinaryOp, ScalarValue};
use crate::config::CassieRuntimeLimits;
use crate::types::{SqlArray, Value};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use std::time::Instant;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now())
}

fn keys(values: Vec<Value>) -> ScalarValue {
    ScalarValue::Array(SqlArray::from_elements(values).expect("native keys"))
}

#[test]
fn should_match_value_existence_for_duplicate_strings_with_null_keys() {
    // Arrange
    let controls = controls();
    let cases = [
        (
            r#"{"a":1,"\u0061":2}"#,
            BinaryOp::JsonbKeyExists,
            ScalarValue::Str("a".into()),
        ),
        (
            r#"["x",1,null]"#,
            BinaryOp::JsonbKeyExists,
            ScalarValue::Str("x".into()),
        ),
        (
            r#""x""#,
            BinaryOp::JsonbKeyExists,
            ScalarValue::Str("x".into()),
        ),
        ("3", BinaryOp::JsonbKeyExists, ScalarValue::Str("3".into())),
        (
            r#"{"$serde_json::private::RawValue":"\"x\""}"#,
            BinaryOp::JsonbKeyExists,
            ScalarValue::Str("x".into()),
        ),
        (
            r#"{"$serde_json::private::Number":"7"}"#,
            BinaryOp::JsonbKeyExists,
            ScalarValue::Str("7".into()),
        ),
        (
            "null",
            BinaryOp::JsonbKeyExists,
            ScalarValue::Str("null".into()),
        ),
        ("{}", BinaryOp::JsonbKeyExistsAny, keys(vec![Value::Null])),
        ("{}", BinaryOp::JsonbKeyExistsAll, keys(vec![Value::Null])),
        ("{}", BinaryOp::JsonbKeyExistsAny, keys(vec![])),
        ("{}", BinaryOp::JsonbKeyExistsAll, keys(vec![])),
        (
            r#"{"a":1}"#,
            BinaryOp::JsonbKeyExistsAll,
            keys(vec![Value::String("a".into()), Value::Null]),
        ),
    ];
    // Act / Assert
    for (source, op, rhs) in cases {
        let left = ScalarValue::Json(source.into());
        let expected = evaluate(&left, &op, &rhs).expect("legacy");
        let actual = evaluate_controlled(&left, &op, &rhs, &controls)
            .expect("controlled")
            .expect("supported");
        // Assert
        assert!(
            matches!((actual, expected), (ScalarValue::Bool(a), ScalarValue::Bool(b)) if a == b)
        );
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_preserve_value_sentinel_with_document_before_operand_errors() {
    // Arrange
    let controls = controls();
    let invalid_documents = ["[}", r#"{"$serde_json::private::Number":"bad"}"#];
    let incompatible = ScalarValue::Bool(true);
    // Act / Assert
    for source in invalid_documents {
        let left = ScalarValue::Json(source.into());
        let expected = evaluate(&left, &BinaryOp::JsonbKeyExists, &incompatible)
            .expect_err("legacy error")
            .to_string();
        let candidate =
            evaluate_controlled(&left, &BinaryOp::JsonbKeyExists, &incompatible, &controls)
                .expect("fallback");
        assert!(candidate.is_none());
        let actual = evaluate(&left, &BinaryOp::JsonbKeyExists, &incompatible)
            .expect_err("fallback error")
            .to_string();
        assert_eq!(actual, expected);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_validate_all_native_keys_before_short_circuiting() {
    // Arrange
    let controls = controls();
    let left = ScalarValue::Json(r#"{"a":1}"#.into());
    let rhs = keys(vec![Value::String("a".into()), Value::Int64(1)]);
    // Act / Assert
    // Assert
    assert!(
        evaluate_controlled(&left, &BinaryOp::JsonbKeyExistsAny, &rhs, &controls)
            .expect("fallback")
            .is_none()
    );
    assert!(evaluate(&left, &BinaryOp::JsonbKeyExistsAny, &rhs).is_err());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_arena_after_precanceled_existence() {
    // Arrange
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let left = ScalarValue::Json(r#"{"a":1}"#.into());
    let rhs = ScalarValue::Str("a".into());
    cancellation.cancel();
    // Act
    let result = evaluate_controlled(&left, &BinaryOp::JsonbKeyExists, &rhs, &controls);
    // Assert
    assert!(result.is_err());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_match_value_existence_with_owned_string_backed_key_arrays() {
    // Arrange
    let controls = controls();
    let documents = [r#"{"a":1,"b":2}"#, r#"["a","b",3]"#, r#""a""#];
    let key_arrays = [
        "{a,b}",
        "{missing,NULL}",
        "{}",
        r#"["a",null]"#,
        r#"[{"$serde_json::private::RawValue":"\"a\""}]"#,
    ];
    // Act / Assert
    for document in documents {
        for text in key_arrays {
            for op in [BinaryOp::JsonbKeyExistsAny, BinaryOp::JsonbKeyExistsAll] {
                let left = ScalarValue::Json(document.into());
                let right = ScalarValue::Str(text.into());
                let expected = evaluate(&left, &op, &right).expect("legacy");
                let actual = evaluate_controlled(&left, &op, &right, &controls)
                    .expect("controlled")
                    .expect("owned key array");
                // Assert
                assert!(
                    matches!((actual, expected), (ScalarValue::Bool(a), ScalarValue::Bool(b)) if a == b),
                    "{document} {text}"
                );
                assert_eq!(controls.current_query_memory_bytes(), 0);
            }
        }
    }
}

#[test]
fn should_leave_malformed_string_keys_with_document_errors_on_legacy_paths() {
    // Arrange
    let controls = controls();
    let malformed_keys = ScalarValue::Str("{a,}".into());
    let valid = ScalarValue::Json("{}".into());
    let invalid = ScalarValue::Json("[\u{7d}".into());
    // Act
    for document in [&valid, &invalid] {
        let expected = evaluate(document, &BinaryOp::JsonbKeyExistsAny, &malformed_keys)
            .expect_err("legacy error")
            .to_string();
        let candidate = evaluate_controlled(
            document,
            &BinaryOp::JsonbKeyExistsAny,
            &malformed_keys,
            &controls,
        )
        .expect("fallback");
        // Assert
        assert!(candidate.is_none());
        let actual = evaluate(document, &BinaryOp::JsonbKeyExistsAny, &malformed_keys)
            .expect_err("fallback error")
            .to_string();
        assert_eq!(actual, expected);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_enforce_string_backed_key_with_document_owner_overlap() {
    // Arrange
    let left = ScalarValue::Json(r#"{"a":1,"b":2}"#.into());
    let right = ScalarValue::Str(r#"["a","b"]"#.into());
    let baseline = controls();
    let result = evaluate_controlled(&left, &BinaryOp::JsonbKeyExistsAll, &right, &baseline)
        .expect("baseline");
    let peak = baseline.peak_query_memory_bytes();
    drop(result);
    // Assert
    assert_eq!(baseline.current_query_memory_bytes(), 0);
    // Act / Assert
    for (budget, succeeds) in [(peak, true), (peak - 1, false)] {
        let limits = CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            query_timeout_ms: 0,
            ..CassieRuntimeLimits::default()
        };
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let result = evaluate_controlled(&left, &BinaryOp::JsonbKeyExistsAll, &right, &controls);
        assert_eq!(result.is_ok(), succeeds);
        drop(result);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_release_string_keys_with_document_after_parse_cancellation() {
    // Arrange
    let cancel = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancel.clone(),
    );
    let left = ScalarValue::Json(r#"{"a":1}"#.into());
    let right = ScalarValue::Str("{a}".into());
    crate::executor::filter::json_delete::cancel_after_owned_path_once(cancel.clone());
    // Act
    let result = evaluate_controlled(&left, &BinaryOp::JsonbKeyExistsAny, &right, &controls);
    // Assert
    assert!(cancel.is_canceled());
    assert!(result.is_err());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_flatten_multidimensional_text_array_literals_for_key_existence() {
    // Arrange
    let controls = controls();
    let document = ScalarValue::Json(r#"{"a":1,"b":2}"#.into());
    let cases = [
        (BinaryOp::JsonbKeyExistsAny, "{{z,b}}", true),
        (BinaryOp::JsonbKeyExistsAll, "{{a,z}}", false),
        (BinaryOp::JsonbKeyExistsAll, "{{a,b}}", true),
        (BinaryOp::JsonbKeyExistsAny, "[0:0][3:4]={{z,b}}", true),
        (BinaryOp::JsonbKeyExistsAll, "[0:0][3:4]={{a,z}}", false),
        (BinaryOp::JsonbKeyExistsAny, "{{z,NULL}}", false),
        (BinaryOp::JsonbKeyExistsAll, "{{a,NULL}}", true),
    ];
    for (op, input, expected) in cases {
        let right = ScalarValue::Str(input.into());
        // Act
        let legacy = evaluate(&document, &op, &right).expect("legacy dispatch");
        let controlled = super::super::binary::binary_scalar_with_controls(
            &document,
            &op,
            &right,
            Some(&controls),
        )
        .expect("controlled dispatch");
        // Assert
        assert!(
            matches!(legacy, ScalarValue::Bool(actual) if actual == expected),
            "{input}"
        );
        assert!(
            matches!(controlled, ScalarValue::Bool(actual) if actual == expected),
            "{input}"
        );
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_preserve_ragged_array_with_document_error_priority_for_key_existence() {
    // Arrange
    let controls = controls();
    let ragged = ScalarValue::Str("{{a},{b,c}}".into());
    let document = ScalarValue::Json("{}".into());
    let invalid_document = ScalarValue::Json("[\u{7d}".into());
    // Act
    let ragged_error = super::super::binary::binary_scalar_with_controls(
        &document,
        &BinaryOp::JsonbKeyExistsAny,
        &ragged,
        Some(&controls),
    )
    .expect_err("ragged");
    let document_error = super::super::binary::binary_scalar_with_controls(
        &invalid_document,
        &BinaryOp::JsonbKeyExistsAny,
        &ragged,
        Some(&controls),
    )
    .expect_err("document");
    // Assert
    assert!(ragged_error.to_string().contains("array"));
    assert!(document_error.to_string().contains("JSON"));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_keep_native_one_dimensional_with_json_array_key_parity() {
    // Arrange
    let controls = controls();
    let document = ScalarValue::Json(r#"{"a":1,"b":2}"#.into());
    let native = ScalarValue::Array(
        SqlArray::new(
            vec![
                crate::types::ArrayDimension {
                    length: 1,
                    lower_bound: 0,
                },
                crate::types::ArrayDimension {
                    length: 2,
                    lower_bound: 3,
                },
            ],
            vec![Value::String("z".into()), Value::String("b".into())],
        )
        .expect("rectangular native keys"),
    );
    let inputs = [
        native,
        ScalarValue::Str("{z,b}".into()),
        ScalarValue::Str(r#"["z","b"]"#.into()),
    ];
    for input in inputs {
        // Act
        let result = super::super::binary::binary_scalar_with_controls(
            &document,
            &BinaryOp::JsonbKeyExistsAny,
            &input,
            Some(&controls),
        )
        .expect("key existence");
        // Assert
        assert!(matches!(result, ScalarValue::Bool(true)));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
