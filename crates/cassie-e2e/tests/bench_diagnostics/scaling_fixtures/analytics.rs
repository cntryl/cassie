use std::path::PathBuf;

use cassie::runtime::ParallelAggregationSnapshot;
use cassie_test_support::support_sql::new_in_memory_cassie;
use serde_json::json;

use super::workloads::{
    assert_window_frame_preflight, assert_worker_execution, worker_query, BenchContext,
};

const ROWS: usize = 12;

fn analytical_fixture() -> BenchContext {
    let cassie = new_in_memory_cassie().expect("create an in-memory benchmark fixture");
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
