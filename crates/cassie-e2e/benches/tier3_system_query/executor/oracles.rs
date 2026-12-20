use cassie::types::{DataType, Value};
use cassie_engine::runtime::RuntimeMetricsSnapshot;
use cassie_runtime::QueryResult;

use super::{Fixture, FIXTURE_ROWS, PIVOT, RUN_ROWS, SQL};

pub(super) fn should_match_each_duplicate_to_the_one_equal_probe(fixture: &Fixture) {
    // Arrange
    let explain = fixture.query(&format!("EXPLAIN {SQL}"));
    let plan = explain
        .rows()
        .iter()
        .flatten()
        .filter_map(|column| match column {
            Value::String(line) => Some(line.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    for token in [
        "access_path=runtime_join",
        "fallback_reason=runtime-join-required",
        "join_strategy=merge",
        "join_fallback_reason=none",
    ] {
        assert!(
            plan.split_ascii_whitespace().any(|field| field == token),
            "missing {token} in {plan}"
        );
    }
    drop(explain);
    fixture.cassie.runtime().invalidate_plan_cache();
    let before = fixture.cassie.runtime().snapshot();

    // Act
    let result = fixture.query(SQL);

    // Assert
    assert_shape(&result);
    let pivot = signed(PIVOT);
    for (tag, row) in result.rows().iter().enumerate() {
        assert_eq!(row, &[Value::Int64(pivot), Value::Int64(signed(tag))]);
    }
    drop(result);
    assert_work(&before, &fixture.cassie.runtime().snapshot(), 1);
}

pub(super) fn assert_shape(result: &QueryResult) {
    assert_eq!(result.row_count(), RUN_ROWS);
    assert_eq!(result.columns().len(), 2);
    assert!(result
        .columns()
        .iter()
        .all(|column| column.type_oid == DataType::BigInt.type_oid()));
}

pub(super) fn assert_work(
    before: &RuntimeMetricsSnapshot,
    after: &RuntimeMetricsSnapshot,
    calls: u64,
) {
    assert_ne!(calls, 0);
    let old = &before.joins;
    let new = &after.joins;
    assert_eq!(new.executions - old.executions, calls);
    assert_eq!(new.merge_joins - old.merge_joins, calls);
    assert_eq!(new.vectorized_joins, old.vectorized_joins);
    assert_eq!(new.fallback_joins, old.fallback_joins);
    let mut input_sizes = [
        new.left_input_rows_total - old.left_input_rows_total,
        new.right_input_rows_total - old.right_input_rows_total,
    ];
    input_sizes.sort_unstable();
    let repeated = u64::try_from(RUN_ROWS).expect("duplicate count fits u64");
    let probes = u64::try_from(FIXTURE_ROWS).expect("probe count fits u64");
    assert_eq!(input_sizes, [repeated * calls, probes * calls]);
    assert_eq!(
        new.matched_rows_total - old.matched_rows_total,
        repeated * calls
    );
    assert_eq!(
        new.output_rows_total - old.output_rows_total,
        repeated * calls
    );
    assert_eq!(new.last_strategy, "merge");
    assert_eq!(new.last_fallback_reason, "");
    assert_eq!(after.plan_cache.hits, before.plan_cache.hits);
    assert_eq!(after.plan_cache.misses - before.plan_cache.misses, calls);
    assert_eq!(
        after.execution_result_cache.hits,
        before.execution_result_cache.hits
    );
    assert_eq!(after.execution_result_cache.entries, 0);
    assert_eq!(after.query.current_accounted_memory_bytes, 0);
    assert_eq!(after.runtime.running_queries, 0);
    assert_eq!(after.runtime.active_operator_workers, 0);
}

fn signed(value: usize) -> i64 {
    i64::try_from(value).expect("fixture value fits i64")
}
