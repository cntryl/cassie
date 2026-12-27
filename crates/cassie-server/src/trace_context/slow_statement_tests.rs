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
