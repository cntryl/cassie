use super::{limits_from_env, CassieRuntimeLimits};

#[test]
fn should_default_to_256_mib_per_query_without_a_row_limit() {
    // Arrange
    let unset = |_: &str| None;

    // Act
    let limits = limits_from_env(&unset, &CassieRuntimeLimits::default()).expect("default limits");

    // Assert
    assert_eq!(limits.query_memory_budget_bytes, 256 * 1024 * 1024);
    assert_eq!(limits.max_result_rows, usize::MAX);
    assert_eq!(
        limits.repeatable_read_history_memory_budget_bytes,
        10 * 1024 * 1024
    );
}
