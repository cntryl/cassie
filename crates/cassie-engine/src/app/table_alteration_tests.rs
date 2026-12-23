use super::*;
use crate::config::CassieRuntimeLimits;
use std::time::Instant;

fn controls(query_timeout_ms: u64) -> QueryExecutionControls {
    let limits = CassieRuntimeLimits {
        query_timeout_ms,
        ..CassieRuntimeLimits::default()
    };
    QueryExecutionControls::from_limits(&limits, Instant::now())
}

fn admits_commit(lock: &TableAlteration) -> bool {
    lock.try_commit_for(Duration::ZERO).is_some()
}

#[test]
fn should_admit_no_commit_until_every_running_alteration_ends() {
    // Arrange
    let lock = TableAlteration::default();
    let controls = controls(10_000);

    // Act
    let first = lock.alter(&controls).expect("first alteration");
    let second = lock.alter(&controls).expect("second alteration");
    let beside_both = admits_commit(&lock);
    drop(first);
    let beside_one = admits_commit(&lock);
    drop(second);
    let afterwards = admits_commit(&lock);

    // Assert
    assert_eq!((beside_both, beside_one, afterwards), (false, false, true));
}

#[test]
fn should_admit_commits_again_after_a_waiting_alteration_times_out() {
    // Arrange
    let lock = TableAlteration::default();
    let commit = lock.try_commit_for(Duration::ZERO).expect("first commit");

    // Act
    let error = lock.alter(&controls(20)).expect_err("a commit is running");
    let beside_a_commit = admits_commit(&lock);
    drop(commit);
    let altered = lock.alter(&controls(10_000)).is_ok();

    // Assert
    assert_eq!(error.sql_state(), "57014");
    assert!(beside_a_commit);
    assert!(altered);
}

#[test]
fn should_hold_back_new_commits_while_an_alteration_waits() {
    // Arrange
    let lock = TableAlteration::default();
    lock.state.lock().waiting = 1;

    // Act
    let admitted = admits_commit(&lock);

    // Assert
    assert!(!admitted);
}
