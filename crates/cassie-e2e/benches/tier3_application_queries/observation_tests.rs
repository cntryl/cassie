/// Refs #1864, #1851
#[test]
fn should_capture_each_typed_plan_phase_with_its_request_outcome() {
    use super::{capture_typed_work, CaptureData};
    use serde_json::json;

    // Arrange
    fn record(phase: &str, outcome: &str, retained_bytes: u64) {
        tracing::trace!(
            target: "cassie::typed_profile",
            event = "typed_plan_work",
            phase,
            outcome,
            elapsed_ns = 5_000_000_000_u64,
            count = 1_u64,
            retained_bytes,
        );
    }

    // Act
    let ((), CaptureData { events, omitted }) = capture_typed_work(|| {
        record("memo", "installed", 8192);
        record("anchor", "excluded", 0);
        std::thread::spawn(|| record("execute", "served", 0))
            .join()
            .expect("worker");
        record("execute", "declined", 0);
    });

    // Assert
    assert_eq!(
        events,
        [
            json!({"event":"typed_plan_work", "phase":"memo", "outcome":"installed",
                "elapsed_ns":5_000_000_000_u64, "count":1, "retained_bytes":8192}),
            json!({"event":"typed_plan_work", "phase":"anchor", "outcome":"excluded",
                "elapsed_ns":5_000_000_000_u64, "count":1, "retained_bytes":0}),
            json!({"event":"typed_plan_work", "phase":"execute", "outcome":"declined",
                "elapsed_ns":5_000_000_000_u64, "count":1, "retained_bytes":0}),
        ]
    );
    assert_eq!(omitted, 0);
}

#[test]
fn should_capture_only_typed_work_on_the_request_thread() {
    use super::{capture_typed_work, CaptureData};
    use serde_json::json;

    // Arrange
    fn transport(rows: u64) {
        tracing::trace!(target: "cassie::typed_profile", event = "typed_transport_batch", rows);
    }

    // Act
    transport(1);
    let ((), CaptureData { events, omitted }) = capture_typed_work(|| {
        transport(2);
        tracing::trace!(target: "cassie::unrelated", event = "typed_transport_batch", rows = 3);
        tracing::trace!(target: "cassie::typed_profile", event = "unrelated_event", rows = 4);
        std::thread::spawn(|| transport(5)).join().expect("worker");
        tracing::trace!(target: "cassie::typed_profile", event = "typed_grouped_aggregate_complete",
            output_groups = 6_u64);
        tracing::trace!(target: "cassie::typed_profile", event = "typed_cached_lane_selection_complete",
            examined_rows = 11_u64, transported_rows = 0_u64);
        tracing::trace!(target: "cassie::typed_profile", event = "typed_join_output_maps",
            rows = 3_u64, retained_entries_copied = 9_u64);
        tracing::trace!(target: "cassie::typed_profile", event = "typed_join_probe_keys",
            direct_integer_heads = 4_u64, cell_heads = 0_u64);
        tracing::trace!(target: "cassie::typed_profile", event = "projection_distinct_work",
            path = "generic", input_rows = 3_u64, generic_input_rows = 3_u64, output_rows = 2_u64);
        tracing::trace!(target: "cassie::typed_profile", event = "sql_execution_result_key_admitted",
            keys = 1_u64, admitted_bytes = 144_u64);
        tracing::trace!(target: "cassie::typed_profile", event = "sql_execution_result_key_attempted",
            keys = 1_u64);
    });
    transport(7);

    // Assert
    assert_eq!(
        events,
        [
            json!({"event": "typed_transport_batch", "rows": 2}),
            json!({"event": "typed_grouped_aggregate_complete", "output_groups": 6}),
            json!({"event": "typed_cached_lane_selection_complete", "examined_rows": 11, "transported_rows": 0}),
            json!({"event": "typed_join_output_maps", "rows": 3, "retained_entries_copied": 9}),
            json!({"event": "typed_join_probe_keys", "direct_integer_heads": 4, "cell_heads": 0}),
            json!({"event": "projection_distinct_work", "path": "generic", "input_rows": 3,
                "generic_input_rows": 3, "output_rows": 2}),
            json!({"event": "sql_execution_result_key_admitted", "keys": 1, "admitted_bytes": 144}),
        ]
    );
    assert_eq!(omitted, 0);
}

#[test]
fn should_report_request_scoped_cache_diagnostics() {
    use super::cache_and_feedback_work;
    use cassie::runtime::RuntimeMetricsSnapshot;
    use serde_json::json;

    // Arrange
    let mut before = RuntimeMetricsSnapshot::default();
    before
        .execution_result_cache
        .bypass_reasons
        .insert("disabled".into(), 16);
    before.feedback.hits = 3;
    before.feedback.writes = 6;
    before.storage.schema.writes = 22;
    let mut after = before.clone();
    after
        .execution_result_cache
        .bypass_reasons
        .insert("disabled".into(), 17);
    after
        .execution_result_cache
        .bypass_reasons
        .insert("memory_budget".into(), 1);
    after.feedback.hits += 1;
    after.feedback.misses += 2;
    after.feedback.writes += 3;
    after.storage.schema.writes += 1;

    // Act
    let work = cache_and_feedback_work(&before, &after);

    // Assert
    assert_eq!(
        work,
        json!({
            "result_cache_bypasses": {"disabled": 1, "memory_budget": 1},
            "feedback": {"hits": 1, "misses": 2, "writes": 3},
            "schema_storage": {"writes": 1, "errors": 0},
        })
    );
}
