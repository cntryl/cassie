use std::time::Duration;

use super::{wait_for_frontier, FrontierKind};
use crate::adapter::CassieError;

#[test]
fn should_wait_until_the_selected_frontier_covers_the_marker() {
    // Arrange
    let mut calls = 0;

    // Act
    let result = wait_for_frontier(FrontierKind::Local, 7, Duration::from_secs(1), || {
        calls += 1;
        Ok((if calls == 1 { 6 } else { 7 }, 0))
    });

    // Assert
    assert!(result.is_ok());
    assert_eq!(calls, 2);
}

#[test]
fn should_require_cloud_frontier_for_cloud_markers() {
    // Arrange
    let mut calls = 0;

    // Act
    let result = wait_for_frontier(FrontierKind::Cloud, 7, Duration::from_secs(1), || {
        calls += 1;
        Ok((9, if calls == 1 { 6 } else { 7 }))
    });

    // Assert
    assert!(result.is_ok());
    assert_eq!(calls, 2);
}

#[test]
fn should_fail_closed_when_the_frontier_does_not_advance() {
    // Arrange
    let sequence = 7;

    // Act
    let result = wait_for_frontier(FrontierKind::Local, sequence, Duration::ZERO, || Ok((6, 0)));

    // Assert
    assert!(result.is_err());
}

#[test]
fn should_propagate_a_frontier_probe_failure() {
    // Arrange
    let failure = || Err(CassieError::Execution("frontier unavailable".to_owned()));

    // Act
    let result = wait_for_frontier(FrontierKind::Local, 7, Duration::from_secs(1), failure);

    // Assert
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("frontier unavailable"));
}
