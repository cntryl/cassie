use super::{AdvisoryKey, AdvisoryLocks, AdvisoryMode, AdvisoryName, AdvisoryScope};
use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryExecutionControls;

const EXCLUSIVE: AdvisoryMode = AdvisoryMode::Exclusive;
const SHARED: AdvisoryMode = AdvisoryMode::Shared;
const SESSION: AdvisoryScope = AdvisoryScope::Session;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), std::time::Instant::now())
}

fn key(name: i64) -> AdvisoryKey {
    AdvisoryKey {
        database: "postgres".to_owned(),
        name: AdvisoryName::One(name),
    }
}

/// Waits until `count` statements wait for a lock.
fn until_waiting(locks: &AdvisoryLocks, count: usize) {
    while locks.registry.lock().waiters.len() < count {
        std::thread::yield_now();
    }
}

/// Refs #2584.
#[test]
fn should_end_one_of_two_waits_that_form_a_deadlock() {
    // Arrange
    let locks = AdvisoryLocks::default();
    locks.try_take(1, &key(1), EXCLUSIVE, SESSION).unwrap();
    locks.try_take(2, &key(2), EXCLUSIVE, SESSION).unwrap();

    std::thread::scope(|scope| {
        let first =
            scope.spawn(|| locks.take_after_wait(1, &key(2), EXCLUSIVE, SESSION, &controls()));
        until_waiting(&locks, 1);

        // Act
        let second = locks.take_after_wait(2, &key(1), EXCLUSIVE, SESSION, &controls());
        locks.release_holder(2, false);

        // Assert
        assert_eq!(second.unwrap_err().sql_state(), "40P01");
        first.join().unwrap().unwrap();
    });
    assert!(locks.registry.lock().waiters.is_empty());
}

/// Refs #2584. A stream of shared locks must not keep an exclusive one waiting.
#[test]
fn should_put_new_shared_locks_behind_a_waiting_exclusive_one() {
    // Arrange
    let locks = AdvisoryLocks::default();
    locks.try_take(1, &key(1), SHARED, SESSION).unwrap();

    std::thread::scope(|scope| {
        let exclusive =
            scope.spawn(|| locks.take_after_wait(2, &key(1), EXCLUSIVE, SESSION, &controls()));
        until_waiting(&locks, 1);

        // Act
        let newcomer = locks.try_take(3, &key(1), SHARED, SESSION).unwrap();
        let holder_again = locks.try_take(1, &key(1), SHARED, SESSION).unwrap();
        locks.release_holder(1, false);

        // Assert
        assert!(!newcomer);
        assert!(holder_again);
        exclusive.join().unwrap().unwrap();
    });
}
