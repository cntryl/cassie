use super::{classification, Crossing};
use std::time::Duration;

/// Refs #1614.
#[test]
fn should_detect_a_slow_statement_regardless_of_its_sampling_decision() {
    // Arrange
    let threshold = Duration::from_millis(5);
    let times = [4, 5, 6].map(Duration::from_millis);

    // Act
    let sampled = times.map(|elapsed| classification(Some(threshold), elapsed, true));
    let unsampled = times.map(|elapsed| classification(Some(threshold), elapsed, false));
    let disabled = classification(None, times[2], false);

    // Assert
    assert_eq!(sampled, [Crossing::None, Crossing::Event, Crossing::Event]);
    assert_eq!(
        unsampled,
        [Crossing::None, Crossing::LinkedRoot, Crossing::LinkedRoot]
    );
    assert_eq!(disabled, Crossing::None);
}

/// Refs #1614.
#[test]
fn should_exclude_following_work_before_finishing_a_held_statement() {
    // Arrange
    let start = std::time::Instant::now();
    let response = start + Duration::from_millis(3);
    let next_work_finished = start + Duration::from_millis(50);
    let mut first = super::StatementElapsed::new(start);
    let mut second = super::StatementElapsed::new(response);
    first.stop(response);
    second.stop(next_work_finished);

    // Act
    let superseded = first.elapsed(next_work_finished);
    second.resume(start + Duration::from_millis(100));
    let committed = second.elapsed(start + Duration::from_millis(104));

    // Assert
    assert_eq!(superseded, Duration::from_millis(3));
    assert_eq!(committed, Duration::from_millis(51));
}
