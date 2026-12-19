use std::time::{Duration, Instant};

use crate::controls::test_pause::aggregate::pause_direct_handle_after_aggregate_input;
use crate::controls::ExecutionSettings;
use crate::controls::{QueryCancellationHandle, QueryExecutionControls};
use crate::request::DEADLINE_CHECK_LANES;
use crate::CassieError;

fn controls_started(ago: Duration) -> QueryExecutionControls {
    let started_at = Instant::now()
        .checked_sub(ago)
        .expect("monotonic clock covers the test interval");
    QueryExecutionControls::from_limits(&ExecutionSettings::default(), started_at)
}

#[test]
fn should_read_the_deadline_once_per_check_interval() {
    // Arrange
    let controls = controls_started(Duration::ZERO);
    let before = QueryExecutionControls::deadline_reads();

    // Act
    for lane in 0..2 * DEADLINE_CHECK_LANES {
        controls.check_interruption_at(lane).expect("live query");
    }

    // Assert
    assert_eq!(QueryExecutionControls::deadline_reads() - before, 2);
}

#[test]
fn should_report_an_expired_deadline_on_the_first_lane() {
    // Arrange
    let controls = controls_started(Duration::from_secs(60));

    // Act
    let result = controls.check_interruption_at(0);

    // Assert
    assert!(matches!(result, Err(CassieError::DeadlineExceeded)));
}

#[test]
fn should_skip_the_deadline_between_check_intervals() {
    // Arrange
    let controls = controls_started(Duration::from_secs(60));

    // Act
    let result = controls.check_interruption_at(DEADLINE_CHECK_LANES - 1);

    // Assert
    assert!(result.is_ok());
}

#[test]
fn should_report_cancellation_between_check_intervals() {
    // Arrange
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &ExecutionSettings::default(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();

    // Act
    let result = controls.check_interruption_at(DEADLINE_CHECK_LANES - 1);

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
}

#[test]
fn should_read_the_deadline_on_every_lane_while_a_test_pause_is_configured() {
    // Arrange
    let mut cancellation = QueryCancellationHandle::new();
    let (_selected, _resume) = pause_direct_handle_after_aggregate_input(&mut cancellation);
    let started_at = Instant::now()
        .checked_sub(Duration::from_secs(60))
        .expect("monotonic clock covers the test interval");
    let controls = QueryExecutionControls::with_cancellation(
        &ExecutionSettings::default(),
        started_at,
        cancellation,
    );

    // Act
    let result = controls.check_interruption_at(DEADLINE_CHECK_LANES - 1);

    // Assert
    assert!(matches!(result, Err(CassieError::DeadlineExceeded)));
}

#[test]
fn should_leave_the_deadline_to_the_operator_loop_when_checking_cancellation() {
    // Arrange
    let controls = controls_started(Duration::from_secs(60));
    let before = QueryExecutionControls::deadline_reads();

    // Act
    let result = controls.check_canceled();

    // Assert
    assert!(result.is_ok());
    assert_eq!(QueryExecutionControls::deadline_reads(), before);
}
