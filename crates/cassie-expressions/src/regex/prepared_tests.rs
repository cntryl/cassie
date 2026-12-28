use super::{compiler, regexp_count, regexp_like};
use cassie_core::types::Value;
use cassie_runtime::controls::{
    ExecutionSettings, QueryCancellationHandle, QueryExecutionControls,
};
use std::time::Instant;

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_memory_budget_bytes: budget,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    )
}

/// Refs #2054.
#[test]
fn should_compile_each_required_mode_once_during_a_statement() {
    // Arrange
    let controls = controls(8 * 1024 * 1024);
    let memory = controls.request_memory().clone();
    let before = compiler::native_builds();

    // Act
    for row in 0..100 {
        let input = if row % 2 == 0 { "aaa" } else { "b" };
        let args = [Value::from(input), Value::from("a|aa")];
        let expected = if row % 2 == 0 { 2 } else { 0 };
        assert_eq!(
            regexp_count(&args, Some(&controls)).unwrap(),
            Value::Int64(expected)
        );
        assert_eq!(
            regexp_like(&args, Some(&controls)).unwrap(),
            Value::Bool(expected > 0)
        );
    }

    // Assert
    assert_eq!(compiler::native_builds() - before, 2);
    let retained = controls.current_query_memory_bytes();
    assert!((1..=1024 * 1024).contains(&retained));
    drop(controls);
    assert_eq!(memory.current_bytes(), 0);
}

/// Refs #2054.
#[test]
fn should_separate_patterns_by_effective_flags_with_fresh_statement_state() {
    // Arrange
    let first = controls(8 * 1024 * 1024);
    let second = controls(8 * 1024 * 1024);
    let before = compiler::native_builds();

    // Act
    for statement in [&first, &second] {
        for (pattern, flags, expected) in [("a", "i", true), ("a", "c", false), ("b", "i", false)] {
            let args = [Value::from("A"), Value::from(pattern), Value::from(flags)];
            for _ in 0..2 {
                assert_eq!(
                    regexp_like(&args, Some(statement)).unwrap(),
                    Value::Bool(expected)
                );
            }
        }
    }

    // Assert
    assert_eq!(compiler::native_builds() - before, 6);
}

/// Refs #2054.
#[test]
fn should_skip_preparation_for_nulls_or_canceled_evaluations() {
    // Arrange
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        ExecutionSettings::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let before = compiler::native_builds();
    let args = [Value::from("abc"), Value::from("[")];

    // Act
    let null = regexp_like(&[Value::Null, Value::from("[")], Some(&controls));
    let invalid = regexp_like(&args, Some(&controls));
    let after = compiler::native_builds();
    cancellation.cancel();
    let canceled = regexp_like(&args, Some(&controls));

    // Assert
    assert_eq!(null.unwrap(), Value::Null);
    assert!(invalid.is_err());
    assert!(canceled.is_err());
    assert_eq!(after - before, 1);
    assert_eq!(compiler::native_builds(), after);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2054.
#[test]
fn should_keep_normal_evaluation_when_the_cache_cannot_fit() {
    // Arrange
    let controls = controls(64 * 1024);
    let pattern = "a".repeat(24);
    let args = [Value::from("a"), Value::from(pattern)];
    let before = compiler::native_builds();

    // Act
    let first = regexp_like(&args, Some(&controls));
    let second = regexp_like(&args, Some(&controls));

    // Assert
    assert_eq!(first.unwrap(), Value::Bool(false));
    assert_eq!(second.unwrap(), Value::Bool(false));
    assert_eq!(compiler::native_builds() - before, 2);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
