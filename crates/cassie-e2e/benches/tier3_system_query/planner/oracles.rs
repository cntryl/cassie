//! Untimed SQL result oracles for the five-relation planner fixture.

use cassie::types::Value;
use cassie_runtime::QueryResult;

pub(super) fn should_report_the_reordered_join_plan(explain: impl FnOnce() -> QueryResult) {
    // Arrange
    // The eight-row relation is at the opposite end of the input chain from
    // the fact table. The complete, unique key links keep each connected
    // prefix at eight rows, which is the minimum for every position.
    let required_fields = [
        "access_path=runtime_join",
        "fallback_reason=runtime-join-required",
        "join_enumeration=exhaustive",
        "join_order=bench_plan_d08>bench_plan_d16>bench_plan_d32>bench_plan_d64>bench_plan_fact",
        "join_strategy=hash",
    ];

    // Act
    let result = explain();

    // Assert
    let [row] = result.rows() else {
        panic!("expected one textual EXPLAIN row, got {:?}", result.rows());
    };
    let [Value::String(plan)] = row.as_slice() else {
        panic!("expected a textual EXPLAIN plan, got {row:?}");
    };
    for expected in required_fields {
        assert!(
            plan.split_whitespace().any(|field| field == expected),
            "missing {expected} in {plan}"
        );
    }
}

pub(super) fn should_select_and_sort_all_join_matches(execute: impl FnOnce() -> QueryResult) {
    // Arrange
    // Only keys 1 to 8 exist in all four dimensions. The fact's independent
    // row ID sorts those matches in reverse key order.
    let expected = [
        (8, 100_017),
        (7, 100_018),
        (6, 100_019),
        (5, 100_020),
        (4, 100_021),
        (3, 100_022),
        (2, 100_023),
        (1, 100_024),
    ]
    .map(|(key, row)| vec![Value::Int64(key), Value::Int64(row)]);

    // Act
    let result = execute();

    // Assert
    assert_eq!(result.rows(), expected.as_slice());
}

pub(super) fn should_start_the_measured_fixture_without_prior_join_execution(
    snapshot: impl FnOnce() -> cassie_engine::runtime::RuntimeMetricsSnapshot,
) {
    // Arrange
    let expected = [0, 0, 0, 0];

    // Act
    let before_measurement = snapshot();

    // Assert
    assert_eq!(
        [
            before_measurement.joins.executions,
            before_measurement.plan_cache.entries,
            before_measurement.plan_cache.hits,
            before_measurement.plan_cache.misses,
        ],
        expected
    );
}
