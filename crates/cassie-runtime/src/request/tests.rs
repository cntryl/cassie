use std::sync::Arc;
use std::time::{Duration, Instant};

use cassie_core::request::{InterruptionError, RequestCancellation, RequestMemory};

use super::{
    deadline_due, ExplainPhase, QueryMemoryObservation, RequestControlState, TemporalSlot,
    DEADLINE_CHECK_LANES,
};

fn expired_deadline() -> Instant {
    Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("monotonic clock covers the test interval")
}

#[test]
fn should_apply_active_rest_deadline_until_report_conversion() {
    // Arrange
    let controls = RequestControlState::new(RequestMemory::new(1024), Some(expired_deadline()));
    let cancellation = RequestCancellation::new();
    let report_controls = controls
        .rest_report_controls()
        .expect("REST requests can retire their response deadline");

    // Act
    let active = controls.interruption(None, &cancellation).check();
    let retired = report_controls.interruption(None, &cancellation).check();

    // Assert
    assert_eq!(active, Err(InterruptionError::DeadlineExceeded));
    assert_eq!(retired, Ok(()));
}

#[test]
fn should_preserve_sql_deadline_after_rest_deadline_retirement() {
    // Arrange
    let controls = RequestControlState::new(
        RequestMemory::new(1024),
        Some(Instant::now() + Duration::from_secs(60)),
    );
    let report_controls = controls
        .rest_report_controls()
        .expect("REST deadline is active");
    let cancellation = RequestCancellation::new();

    // Act
    let result = report_controls
        .interruption(Some(expired_deadline()), &cancellation)
        .check();

    // Assert
    assert_eq!(result, Err(InterruptionError::DeadlineExceeded));
}

#[test]
fn should_ignore_rest_timer_cancellation_only_after_retirement() {
    // Arrange
    let controls = RequestControlState::new(
        RequestMemory::new(1024),
        Some(Instant::now() + Duration::from_secs(60)),
    );
    let report_controls = controls
        .rest_report_controls()
        .expect("REST deadline is active");
    let cancellation = RequestCancellation::new();
    let rest_canceled = cancellation.cancel_for_rest_deadline();

    // Act
    let active = controls.interruption(None, &cancellation).check();
    let retired = report_controls.interruption(None, &cancellation).check();
    cancellation.cancel();
    let explicitly_canceled = report_controls.interruption(None, &cancellation).check();

    // Assert
    assert!(rest_canceled);
    assert_eq!(active, Err(InterruptionError::Canceled));
    assert_eq!(retired, Ok(()));
    assert_eq!(explicitly_canceled, Err(InterruptionError::Canceled));
}

#[test]
fn should_read_deadlines_at_the_configured_lane_interval() {
    // Arrange
    let no_pause = false;
    let pause_configured = true;

    // Act
    let at_start = deadline_due(0, no_pause);
    let before_interval = deadline_due(DEADLINE_CHECK_LANES - 1, no_pause);
    let at_interval = deadline_due(DEADLINE_CHECK_LANES, no_pause);
    let during_pause = deadline_due(DEADLINE_CHECK_LANES - 1, pause_configured);

    // Assert
    assert!(at_start);
    assert!(!before_interval);
    assert!(at_interval);
    assert!(during_pause);
}

#[test]
fn should_observe_query_memory_without_retaining_its_tracker() {
    // Arrange
    let memory = RequestMemory::new(16);
    let observation = QueryMemoryObservation::new(&memory);
    let reservation = memory.reserve(8).expect("admitted bytes");

    // Act
    let live = observation.current_and_peak_bytes();
    drop(reservation);
    let released = observation.current_and_peak_bytes();
    drop(memory);
    let retired = observation.current_and_peak_bytes();

    // Assert
    assert_eq!(live, (8, 8));
    assert_eq!(released, (0, 8));
    assert_eq!(retired, (0, 0));
}

#[test]
fn should_report_partial_explain_for_the_denied_phase() {
    // Arrange
    let controls = RequestControlState::new(RequestMemory::new(8), None).with_partial_explain();
    let phase = ExplainPhase::Sort;
    let checkpoint = controls
        .begin_explain_phase(phase)
        .expect("partial EXPLAIN observer is installed");
    let refusal = controls.memory().reserve(9);
    if refusal.is_err() {
        controls.record_explain_phase_failure(checkpoint, phase, Some(2));
    }
    let refusal = refusal.expect_err("reservation exceeds the query budget");
    let message = format!(
        "query memory budget exceeded: {} > {}",
        refusal.requested, refusal.budget
    );

    // Act
    let diagnostic = controls
        .partial_explain_diagnostic(&message, controls.memory().peak_bytes())
        .expect("EXPLAIN ANALYZE reports the denied phase");

    // Assert
    assert_eq!(diagnostic.sql_state, "54000");
    assert_eq!(diagnostic.message, message);
    let detail = diagnostic.detail.expect("partial execution detail");
    assert!(detail.contains("phase=sort operator=sort"));
    assert!(detail.contains("completed_input_rows=2 completed_output_rows=0"));
    assert!(detail.contains("attempted_bytes=9 requested_total_bytes=9 limit_bytes=8"));
}

#[test]
fn should_match_temporal_settings_only_to_the_installed_session() {
    // Arrange
    let session = Arc::new(cassie_core::types::extended::temporal::TemporalSession::default());
    let unrelated = Arc::new(cassie_core::types::extended::temporal::TemporalSession::default());
    let mut slot = TemporalSlot::default();

    // Act
    slot.install(Arc::clone(&session), true);
    let installed = slot.session();
    let installed_mode = slot.is_posix_for(&session);
    let unrelated_mode = slot.is_posix_for(&unrelated);

    // Assert
    assert!(installed.is_some());
    assert!(installed_mode);
    assert!(!unrelated_mode);
}

#[test]
fn should_keep_relational_cte_boundary_local_to_selected_request_derivation() {
    // Arrange
    let request = RequestControlState::new(RequestMemory::new(1024), None);
    let selected = request.for_relational_scalar_cte();
    let sibling = request.clone();

    // Act
    let selected_clone = selected.clone();
    let selected_observer = selected.observe_ordered_join();
    let selected_read = selected.captured_read();
    let sibling_read = sibling.captured_read();

    // Assert
    assert!(selected.uses_relational_cte_boundary());
    assert!(selected_clone.uses_relational_cte_boundary());
    assert!(selected_observer.uses_relational_cte_boundary());
    assert!(selected_read.uses_relational_cte_boundary());
    assert!(!request.uses_relational_cte_boundary());
    assert!(!sibling.uses_relational_cte_boundary());
    assert!(!sibling_read.uses_relational_cte_boundary());
}
