use super::*;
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
        let mut stream = TypedScanStream::open(
            &cassie, Some(&session), "facts", &[column.to_owned()], &controls,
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
        let retained = cache.metrics()["retained_bytes"].as_u64().unwrap();
        assert!(u64::try_from(controls.current_query_memory_bytes()).unwrap() <= retained);
        (values, cache.metrics())
    };

    // Act
    let cold = read("n", 256);
    let filled = read("n", 256);
    let warm = read("n", 256);
    let narrow = read("n", 1);
    let other = read("id", 256);
    cassie.execute_sql(&session, "UPDATE facts SET n = 11 WHERE id = 1", vec![]).unwrap();
    let changed = read("n", 256);

    // Assert
    let original = vec![Value::Int64(9), Value::Int64(4)];
    assert_eq!(cold.0, original);
    assert_eq!(filled.0, original);
    assert_eq!(warm.0, original);
    assert_eq!(narrow.0, original);
    assert_eq!(other.0, vec![Value::Int64(1), Value::Int64(2)]);
    assert_eq!(changed.0, vec![Value::Int64(11), Value::Int64(4)]);
    assert_eq!(cold.1["hits"], 0);
    assert_eq!(filled.1["hits"], 0);
    assert_eq!(warm.1["hits"], 1);
    assert_eq!(narrow.1["hits"], 1);
    assert_eq!(other.1["hits"], 1);
    assert_eq!(changed.1["hits"], 1);
    assert!(filled.1["retained_bytes"].as_u64().unwrap() > 0);
    assert_eq!(cassie.midge.lane_cache_metrics().fills, 0);
}
