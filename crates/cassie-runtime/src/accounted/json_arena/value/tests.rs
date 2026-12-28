use std::time::Instant;

use super::{parse_value, ValueParseError};
use crate::controls::ExecutionSettings;
use crate::controls::QueryCancellationHandle;
use crate::controls::QueryExecutionControls;
use crate::CassieError;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(ExecutionSettings::default(), Instant::now())
}

#[test]
fn should_preserve_number_looking_key_as_an_ordinary_json_field() {
    // Arrange
    let controls = controls();
    let input = br#"{"$serde_json::private::Number":"ordinary"}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(
        actual.get(),
        &serde_json::json!({"$serde_json::private::Number": "ordinary"})
    );
}

#[test]
fn should_preserve_raw_value_looking_key_as_an_ordinary_json_field() {
    // Arrange
    let controls = controls();
    let input = br#"{"$serde_json::private::RawValue":"[1,]"}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(
        actual.get(),
        &serde_json::json!({"$serde_json::private::RawValue": "[1,]"})
    );
}

#[test]
fn should_preserve_reserved_looking_keys_inside_nested_objects() {
    // Arrange
    let controls = controls();
    let input = br#"{"nested":{"$serde_json::private::Number":"not-a-number","$serde_json::private::RawValue":"[1,]"}}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(
        actual.get(),
        &serde_json::json!({"nested": {"$serde_json::private::Number": "not-a-number", "$serde_json::private::RawValue": "[1,]"}})
    );
}

#[test]
fn should_resolve_escaped_duplicate_object_keys_before_value_materialization() {
    // Arrange
    let controls = controls();
    let input = br#"{"$serde_json::private::Number":"first","$serde_json\u003a\u003aprivate::Number":"last"}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(
        actual.get(),
        &serde_json::json!({"$serde_json::private::Number": "last"})
    );
}

#[test]
fn should_preserve_exact_json_number_lexeme_during_materialization() {
    // Arrange
    let controls = controls();
    let input = br#"{"exact":1.2300e+5}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(
        actual.get()["exact"].as_number().expect("number").as_str(),
        "1.2300e+5"
    );
}

#[test]
fn should_retain_json_parse_reservation_until_the_materialized_value_drops() {
    // Arrange
    let controls = controls();
    let input =
        br#"{"$serde_json::private::Number":"ordinary","$serde_json::private::RawValue":"[1,]"}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert!(actual.accounted_bytes() >= input.len());
    assert!(controls.current_query_memory_bytes() > 0);
    drop(actual);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_json_parse_reservations_after_invalid_input() {
    // Arrange
    let controls = controls();

    // Act
    let result = parse_value(b"[1,]", &controls);

    // Assert
    assert!(matches!(result, Err(ValueParseError::Invalid)));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reject_json_materialization_before_parsing_when_its_bound_exceeds_budget() {
    // Arrange
    let limits = ExecutionSettings {
        query_memory_budget_bytes: 0,
        ..ExecutionSettings::default()
    };
    let controls = QueryExecutionControls::from_limits(limits, Instant::now());

    // Act
    let result = parse_value(b"null", &controls);

    // Assert
    assert!(matches!(
        result,
        Err(ValueParseError::Controlled(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_json_materialization_reservation_when_canceled() {
    // Arrange
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        ExecutionSettings::default(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();

    // Act
    let result = parse_value(br#"{"key":"value"}"#, &controls);

    // Assert
    assert!(matches!(
        result,
        Err(ValueParseError::Controlled(CassieError::QueryCanceled))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2421.
#[test]
fn should_restore_exact_deadline_checks_given_a_failed_stored_document_parse() {
    // Arrange
    let controls = controls();
    let malformed = format!("[{},", "1,".repeat(1024));

    // Act
    let parsed = parse_value(malformed.as_bytes(), &controls);
    let before = QueryExecutionControls::deadline_reads();
    let first = controls.check_json_work();
    let second = controls.check_json_work();

    // Assert
    assert!(matches!(parsed, Err(ValueParseError::Invalid)));
    assert!(first.is_ok() && second.is_ok());
    assert_eq!(QueryExecutionControls::deadline_reads() - before, 2);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2421.
#[test]
fn should_stop_at_the_structural_checkpoint_given_an_expired_stored_document() {
    // Arrange
    let mut controls = controls();
    let cancellation = QueryCancellationHandle::new();
    let canceled = QueryExecutionControls::with_cancellation(
        ExecutionSettings::default(),
        Instant::now(),
        cancellation.clone(),
    );

    // Act
    let (expired, stopped) = super::super::stored_work::within(|| {
        controls.check_json_work().expect("initial work");
        controls.deadline = Some(Instant::now());
        for _ in 1..128 {
            controls
                .check_json_work()
                .expect("within the structural interval");
        }
        let expired = controls.check_json_work();
        cancellation.cancel();
        (expired, canceled.check_json_work())
    });

    // Assert
    assert!(matches!(expired, Err(CassieError::DeadlineExceeded)));
    assert!(matches!(stopped, Err(CassieError::QueryCanceled)));
    assert!(matches!(
        controls.check_interruption(),
        Err(CassieError::DeadlineExceeded)
    ));
}

/// Refs #2421. Small tokens must not pay a clock read on each allocation.
#[test]
fn should_bound_clock_reads_given_many_short_numbers_and_strings() {
    // Arrange
    let controls = QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 30_000,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    );
    let source = format!("[{}0]", r#"1,"a","#.repeat(1024));

    // Act
    let before = QueryExecutionControls::deadline_reads();
    let parsed = parse_value(source.as_bytes(), &controls).unwrap();
    let reads = QueryExecutionControls::deadline_reads() - before;

    // Assert
    assert_eq!(parsed.get().as_array().unwrap().len(), 2049);
    assert!(
        reads <= source.len().div_ceil(8) + 16,
        "{reads} clock reads"
    );
    drop(parsed);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
