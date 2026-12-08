use std::path::PathBuf;

use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::runtime::ParallelAggregationSnapshot;
use cassie_test_support::support_sql::with_test_root_password;
use serde_json::json;

use super::workloads::{
    assert_window_frame_preflight, assert_worker_execution, prepare_legacy_scaling_join_collection,
    worker_query, BenchContext,
};

const ROWS: usize = 12;

fn analytical_fixture() -> BenchContext {
    let mut config =
        with_test_root_password(CassieRuntimeConfig::from_env().expect("runtime config"));
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.parallel_aggregation_workers = 1;
    config.limits.max_query_workers = 1;
    let cassie =
        Cassie::new_in_memory_with_config(config).expect("create an in-memory benchmark fixture");
    let context = BenchContext::start(cassie, PathBuf::new()).expect("start the benchmark fixture");
    context
        .cassie
        .execute_sql(
            &context.session,
            "CREATE TABLE bench_documents (id TEXT, status TEXT, score INT)",
            vec![],
        )
        .expect("declare the fixture columns");
    for index in 0..ROWS {
        let id = format!("doc-{index}");
        let status = if index.is_multiple_of(2) {
            "approved"
        } else {
            "pending"
        };
        context
            .cassie
            .midge
            .put_document(
                "bench_documents",
                Some(id.clone()),
                json!({"id": id, "status": status, "score": index}),
            )
            .expect("seed an analytical fixture row");
    }
    context
}

#[test]
fn should_validate_window_frames_with_the_registered_ordering() {
    // Arrange
    let context = analytical_fixture();

    // Act
    let plan = assert_window_frame_preflight(&context, ROWS);

    // Assert
    assert_eq!(plan.selected_access_path, "collection_scan");
}

#[test]
fn should_verify_exact_aggregate_groups_in_the_single_worker_control() {
    // Arrange
    let context = analytical_fixture();

    // Act
    let rows = worker_query(&context, 1, ROWS).into_inner();

    // Assert
    assert_eq!(rows, 2);
}

#[test]
fn should_admit_the_ordered_grouped_query_with_four_actual_workers() {
    // Arrange
    let mut config = with_test_root_password(CassieRuntimeConfig::default());
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.parallel_aggregation_workers = 4;
    config.limits.max_query_workers = 4;
    config.limits.query_memory_budget_bytes = 4 * 1024 * 1024;
    let cassie = Cassie::new_in_memory_with_config(config).expect("fixture storage");
    let context = BenchContext::start(cassie, PathBuf::new()).expect("benchmark context");
    context
        .cassie
        .execute_sql(
            &context.session,
            "CREATE TABLE bench_documents (id TEXT, status TEXT, score INT, payload TEXT)",
            vec![],
        )
        .expect("declare the fixture columns");
    // Four lanes at the 256-row RowStore projection boundary.
    let rows = 3 * 256 + 1;
    let payload = "x".repeat(6 * 1024);
    context
        .cassie
        .midge
        .put_documents(
            "bench_documents",
            (0..rows)
                .map(|index| {
                    let status = if index % 2 == 0 {
                        "approved"
                    } else {
                        "pending"
                    };
                    (
                        Some(format!("doc-{index:04}")),
                        json!({"status": status, "score": index % 100, "payload": &payload}),
                    )
                })
                .collect(),
        )
        .expect("seed independent aggregate lanes");

    // Act
    let groups = worker_query(&context, 4, rows).into_inner();

    // Assert
    assert_eq!(groups, 2);
}

#[test]
#[should_panic(expected = "one-worker control must not run parallel aggregation")]
fn should_reject_parallel_work_in_the_single_worker_control() {
    // Arrange
    let before = ParallelAggregationSnapshot::default();
    let after = ParallelAggregationSnapshot {
        aggregations: 1,
        workers: 2,
        ..before.clone()
    };

    // Act
    // Assert
    assert_worker_execution(&before, &after, 1);
}

#[test]
fn should_hydrate_scaling_join_cardinalities_at_the_planner_relation_names() {
    // Arrange
    let config = with_test_root_password(CassieRuntimeConfig::default());
    let cassie = Cassie::new_in_memory_with_config(config).expect("fixture storage");
    let context = BenchContext::start(cassie, PathBuf::new()).expect("benchmark context");

    // Act
    for workload in [
        "vectorized_streaming_inner_join",
        "vectorized_fanout_inner_join",
    ] {
        prepare_legacy_scaling_join_collection(&context, 60, workload).expect("seed join variant");
    }
    let cardinalities = context.cassie.catalog.cardinality_snapshot();

    // Assert
    for (collection, rows, field) in [
        ("bench_sparse_users", 60, None),
        ("bench_sparse_orders", 50, None),
        ("bench_fanout_users", 20, Some("user_key")),
        ("bench_fanout_orders", 60, Some("order_user_key")),
    ] {
        let canonical = context.cassie.midge.canonical_collection_name(collection);
        let stats = cardinalities.get(&canonical).expect("stats at planner key");
        assert!(stats.hydrated);
        assert_eq!(stats.row_count, rows);
        assert!(!cardinalities.contains_key(collection));
        if let Some(field) = field {
            let stats = &stats.fields[field];
            assert_eq!(stats.distinct_count, 10);
            assert_eq!(stats.non_null_count, rows);
            assert_eq!(stats.sample_count, rows);
            assert_eq!(stats.confidence, 100);
        }
    }
}
