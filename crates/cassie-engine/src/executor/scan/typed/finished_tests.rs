use super::*;
use crate::app::{SessionReadScope, StatementReadControls, StatementReadScope};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use std::num::NonZeroUsize;
use std::time::Instant;

/// Refs #1875.
#[test]
fn should_reuse_a_finished_heap_input_given_two_complete_scans_when_reading_again() {
    // Arrange
    let mut config = CassieRuntimeConfig::default();
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(64 * 1024 * 1024);
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    for sql in [
        "CREATE TABLE facts (id INT PRIMARY KEY, n BIGINT) USING heap",
        "INSERT INTO facts VALUES (1, 9), (2, 4)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("seed");
    }
    cassie.enable_finished_heap_inputs_for_diagnostics();
    let cache = &cassie.runtime.finished_inputs;
    let read = |column: &str, demand: usize| {
        let controls = cassie.runtime.query_controls(Instant::now());
        let owner = session
            .capture_statement_read(&cassie.midge, &cassie.default_database, &controls)
            .expect("capture the statement snapshot");
        let captured = controls.with_statement_read(Some(owner));
        let read_scope = StatementReadScope::enter(captured.statement_read());
        let overlay =
            SessionReadScope::enter(captured.statement_read().and_then(|owner| owner.overlay()));
        let mut stream = TypedScanStream::open(
            &cassie,
            Some(&session),
            "facts",
            &[column.to_owned()],
            &captured,
        )
        .expect("open")
        .expect("typed scan");
        stream.enable_finished_heap_input();
        let mut values = Vec::new();
        while let Some(batch) = stream.next_batch_bounded(demand).expect("read") {
            for row in 0..batch.len() {
                values.push(batch.value(0, row).expect("column"));
            }
        }
        drop(stream);
        drop(overlay);
        drop(read_scope);
        drop(captured);
        let retained = cache.metrics()["retained_bytes"].as_u64().unwrap();
        assert!(u64::try_from(controls.current_query_memory_bytes()).unwrap() <= retained);
        (values, cache.metrics())
    };

    // Act
    let cold = read("n", 256);
    let filled = read("n", 256);
    let warm = read("n", 256);
    let narrow = read("n", 1);
    cassie.execute_sql(&session, "BEGIN", vec![]).unwrap();
    cassie
        .execute_sql(&session, "UPDATE facts SET n = 77 WHERE id = 1", vec![])
        .unwrap();
    let staged = read("n", 256);
    cassie.execute_sql(&session, "ROLLBACK", vec![]).unwrap();
    let restored = read("n", 256);
    let other = read("id", 256);
    cassie
        .execute_sql(&session, "UPDATE facts SET n = 11 WHERE id = 1", vec![])
        .unwrap();
    // At exactly one page, the cursor needs a separate EOF read.
    let changed = read("n", 2);
    let exact_fill = read("n", 2);
    let exact_warm = read("n", 2);

    // Assert
    let original = vec![Value::Int64(9), Value::Int64(4)];
    assert_eq!(cold.0, original);
    assert_eq!(filled.0, original);
    assert_eq!(warm.0, original);
    assert_eq!(narrow.0, original);
    assert_eq!(staged.0, vec![Value::Int64(77), Value::Int64(4)]);
    assert_eq!(restored.0, original);
    assert_eq!(other.0, vec![Value::Int64(1), Value::Int64(2)]);
    assert_eq!(changed.0, vec![Value::Int64(11), Value::Int64(4)]);
    assert_eq!(cold.1["hits"], 0);
    assert_eq!(filled.1["hits"], 0);
    assert_eq!(warm.1["hits"], 1);
    assert_eq!(narrow.1["hits"], 1);
    assert_eq!(staged.1["hits"], 1);
    assert_eq!(restored.1["hits"], 2);
    assert_eq!(other.1["hits"], 2);
    assert_eq!(changed.1["hits"], 2);
    assert_eq!(exact_fill.0, changed.0);
    assert_eq!(exact_warm.0, changed.0);
    assert_eq!(exact_fill.1["hits"], 2);
    assert_eq!(exact_warm.1["hits"], 3);
    assert!(filled.1["retained_bytes"].as_u64().unwrap() > 0);
    assert!(
        cold.1["retained_bytes"].as_u64().unwrap() < filled.1["retained_bytes"].as_u64().unwrap()
    );
}

/// Refs #1875.
#[test]
fn should_bypass_finished_input_retention_given_a_disabled_shared_cap() {
    // Arrange
    for shared in [None, NonZeroUsize::new(64 * 1024 * 1024)] {
        let mut config = CassieRuntimeConfig::default();
        config.limits.shared_query_memory_budget_bytes = shared;
        if shared.is_some() {
            config.limits.lane_cache_max_bytes = 0;
        }
        let cassie = Cassie::new_in_memory_with_config(config).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("root", None);
        cassie
            .execute_sql(&session, "CREATE TABLE facts (n INT) USING heap", vec![])
            .unwrap();
        cassie
            .execute_sql(&session, "INSERT INTO facts VALUES (9), (4)", vec![])
            .unwrap();
        cassie.enable_finished_heap_inputs_for_diagnostics();

        // Act
        for _ in 0..3 {
            let controls = cassie.runtime.query_controls(Instant::now());
            let mut stream = TypedScanStream::open(
                &cassie,
                Some(&session),
                "facts",
                &["n".to_owned()],
                &controls,
            )
            .unwrap()
            .unwrap();
            stream.enable_finished_heap_input();
            assert_eq!(stream.next_batch().unwrap().unwrap().len(), 2);
            assert!(stream.next_batch().unwrap().is_none());
        }

        // Assert
        let metrics = cassie.runtime.finished_inputs.metrics();
        assert_eq!(metrics["max_bytes"], 0);
        assert_eq!(metrics["retained_bytes"], 0);
        assert_eq!(metrics["hits"], 0);
    }
}

/// Refs #1875. Cached pages still feed the current WHERE and aggregate.
#[test]
fn should_recompute_a_filtered_sum_given_multiple_finished_heap_pages() {
    // Arrange
    let mut config = CassieRuntimeConfig::default();
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(64 * 1024 * 1024);
    config.limits.parallel_aggregation_workers = 1;
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("root", None);
    for sql in [
        "CREATE TABLE sales (id INT PRIMARY KEY, day_id INT, net_cents BIGINT) USING heap",
        "INSERT INTO sales SELECT x, x, x FROM generate_series(1, 513) s(x)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    let query = |upper: usize| {
        let sql = format!(
            "SELECT SUM(net_cents), COUNT(*) FROM sales WHERE day_id BETWEEN 1 AND {upper}"
        );
        cassie
            .execute_sql(&session, &sql, vec![])
            .unwrap()
            .rows()
            .to_vec()
    };
    let direct = query(256);
    cassie.enable_finished_heap_inputs_for_diagnostics();

    // Act
    let first = query(256);
    let second = query(256);
    let warm = query(513);

    // Assert
    assert_eq!(direct, [vec![Value::Int64(32_896), Value::Int64(256)]]);
    assert_eq!(first, direct);
    assert_eq!(second, direct);
    assert_eq!(warm, [vec![Value::Int64(131_841), Value::Int64(513)]]);
    let metrics = cassie.runtime.finished_inputs.metrics();
    assert_eq!(metrics["hits"], 1);
    assert!(metrics["retained_bytes"].as_u64().unwrap() > 0);
}
