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
        assert_eq!(
            regexp_like(&args, Some(&controls)).unwrap(),
            Value::Bool(row % 2 == 0)
        );
    }
    let first_mode_builds = compiler::native_builds() - before;
    // Counting reuses the first program and also needs the longest-match mode.
    for row in 0..100 {
        let input = if row % 2 == 0 { "aaa" } else { "b" };
        let args = [Value::from(input), Value::from("a|aa")];
        let expected = if row % 2 == 0 { 2 } else { 0 };
        assert_eq!(
            regexp_count(&args, Some(&controls)).unwrap(),
            Value::Int64(expected)
        );
    }

    // Assert
    assert_eq!(first_mode_builds, 1);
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

/// Refs #2054.
#[test]
fn should_reclaim_optional_inputs_before_refusing_an_ordinary_reservation() {
    // Arrange
    let budget = 8 * 1024 * 1024;
    let controls = controls(budget);
    let args = [Value::from("abc"), Value::from("a")];
    let before = compiler::native_builds();
    assert_eq!(
        regexp_like(&args, Some(&controls)).unwrap(),
        Value::Bool(true)
    );
    let retained = controls.current_query_memory_bytes();

    // Act
    let ordinary = controls
        .reserve_query_memory(budget)
        .expect("reclaim cached program");
    let admitted = controls.current_query_memory_bytes();
    drop(ordinary);
    let after = controls.current_query_memory_bytes();
    let repeated = regexp_like(&args, Some(&controls));

    // Assert
    assert!(retained > 0);
    assert_eq!(admitted, budget);
    assert_eq!(after, 0);
    assert_eq!(repeated.unwrap(), Value::Bool(true));
    assert_eq!(compiler::native_builds() - before, 2);
}

/// Refs #2054.
#[test]
fn should_keep_a_live_search_charged_after_cache_reclamation() {
    // Arrange
    let budget = 8 * 1024 * 1024;
    let controls = controls(budget);
    let live = compiler::compile("x", "", Some(&controls)).unwrap();
    let before = controls.current_query_memory_bytes();

    // Act
    let refused = controls.reserve_query_memory(budget);
    let after = controls.current_query_memory_bytes();
    let matched = live.is_match("x", Some(&controls));
    drop(live);

    // Assert
    assert!(refused.is_err());
    assert!((1..before).contains(&after));
    assert!(matched.unwrap());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2054.
#[test]
fn should_release_prepared_inputs_after_capturing_a_statement_read() {
    // Arrange
    let budget = 8 * 1024 * 1024;
    let parent = controls(budget);
    let args = [Value::from("abc"), Value::from("a")];
    let before = compiler::native_builds();
    assert_eq!(
        regexp_like(&args, Some(&parent)).unwrap(),
        Value::Bool(true)
    );

    // Act
    let captured = parent.with_statement_read_owner(None);
    drop(parent);
    let matched = regexp_like(&args, Some(&captured)).unwrap();
    let retained = captured.current_query_memory_bytes();
    let ordinary = captured.reserve_query_memory(budget);

    // Assert
    assert_eq!(matched, Value::Bool(true));
    assert_eq!(compiler::native_builds() - before, 1);
    assert!(retained > 0);
    assert!(ordinary.is_ok());
    drop(ordinary);
    assert_eq!(captured.current_query_memory_bytes(), 0);
}
