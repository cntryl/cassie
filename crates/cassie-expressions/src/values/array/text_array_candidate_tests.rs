//! Parity of the accounted text-array candidate with the legacy text-array parser.

use crate::values::array::no_bytea;
use cassie_core::types::DataType;
use cassie_runtime::accounted::json_arena::parse_text_array_candidate;
use cassie_runtime::controls::{
    ExecutionSettings, QueryCancellationHandle, QueryExecutionControls,
};
use std::time::Instant;

fn controls(cancel: QueryCancellationHandle) -> QueryExecutionControls {
    QueryExecutionControls::with_cancellation(&ExecutionSettings::default(), Instant::now(), cancel)
}

#[test]
fn should_preserve_a_string_from_a_single_raw_value_wrapper() {
    // Arrange
    let controls = controls(QueryCancellationHandle::new());
    let input = r#" [{"$serde_json::private::RawValue":"\"ok\""}] "#;
    let old =
        crate::values::array::parse_text_array(input, &DataType::Text, no_bytea).expect("legacy");

    // Act
    let actual = parse_text_array_candidate(input, &controls)
        .expect("candidate")
        .expect("text array");

    // Assert
    assert_eq!(actual.len(), 1);
    assert_eq!(actual.get(0).expect("element"), Some("ok"));
    assert_eq!(
        actual.get(0).expect("element"),
        old.as_array().expect("array")[0].as_str()
    );
    drop(actual);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reject_nested_raw_value_wrappers_as_text_array_elements() {
    // Arrange
    let controls = controls(QueryCancellationHandle::new());
    let inner = serde_json::json!({"$serde_json::private::RawValue":"\"ok\""}).to_string();
    let input = serde_json::json!([{"$serde_json::private::RawValue":inner}]).to_string();

    // Act
    let legacy = crate::values::array::parse_text_array(&input, &DataType::Text, no_bytea);
    let candidate = parse_text_array_candidate(&input, &controls).expect("candidate");

    // Assert
    assert!(legacy.is_err());
    assert!(candidate.is_none());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_leave_nested_sentinel_error_before_later_array_syntax_to_legacy() {
    // Arrange
    let controls = controls(QueryCancellationHandle::new());
    let input = r#"[{"$serde_json::private::RawValue":"["},]"#;
    let old = crate::values::array::parse_text_array(input, &DataType::Text, no_bytea);
    // Act
    let actual = parse_text_array_candidate(input, &controls).expect("candidate");
    // Assert
    assert!(old.is_err());
    assert!(actual.is_none());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_match_existing_value_mode_text_arrays() {
    // Arrange
    let controls = controls(QueryCancellationHandle::new());
    let inputs = [
        r"[]",
        r#"["",null,"NULL","a\\b"]"#,
        r#"["é", "\ud834\udd1e"]"#,
    ];
    // Act / Assert
    for input in inputs {
        let old = crate::values::array::parse_text_array(input, &DataType::Text, no_bytea)
            .expect("legacy array");
        let expected = old.as_array().expect("array");
        let actual = parse_text_array_candidate(input, &controls)
            .expect("candidate")
            .expect("text array");
        // Assert
        assert_eq!(actual.len(), expected.len());
        for (index, value) in expected.iter().enumerate() {
            assert_eq!(actual.get(index).expect("element"), value.as_str());
        }
        drop(actual);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
