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
            json!({"event": "projection_distinct_work", "path": "generic", "input_rows": 3,
                "generic_input_rows": 3, "output_rows": 2}),
            json!({"event": "sql_execution_result_key_admitted", "keys": 1, "admitted_bytes": 144}),
        ]
    );
    assert_eq!(omitted, 0);
}
