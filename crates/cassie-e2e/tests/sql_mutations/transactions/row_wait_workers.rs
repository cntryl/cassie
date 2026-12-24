//! An embedded session that waits for another transaction gives its query
//! worker back. Embedded statements never queue for a worker, so the owner is
//! refused when the waiting session keeps the only one (#2069).

use super::support_sql as support;
use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use std::time::{Duration, Instant};

const BUMP: &str = "UPDATE held SET v = v + 1 WHERE id = 1";
const HANG_GUARD: Duration = Duration::from_secs(10);
/// Ends the waiting statement when the owner cannot commit.
const STATEMENT_DEADLINE_MS: u64 = 20_000;

fn fixture() -> (Cassie, CassieSession) {
    let mut config = support::with_test_root_password(CassieRuntimeConfig::default());
    config.limits.max_query_workers = 1;
    config.limits.query_timeout_ms = STATEMENT_DEADLINE_MS;
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    cassie.startup().expect("startup");
    let owner = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE held (id INT PRIMARY KEY, v INT NOT NULL)",
        "INSERT INTO held VALUES (1, 0), (2, 0)",
    ] {
        cassie.execute_sql(&owner, sql, vec![]).expect(sql);
    }
    (cassie, owner)
}

/// Whether a session waits for another transaction without the only worker,
/// before the guard ends. The wait is registered before the worker is free.
fn waits_without_worker(cassie: &Cassie) -> bool {
    let started = Instant::now();
    while started.elapsed() < HANG_GUARD {
        if cassie.metrics()["transactions"]["unique_waiters"].as_u64() == Some(1)
            && cassie.runtime().try_begin_running_query().is_some()
        {
            return true;
        }
        std::thread::yield_now();
    }
    false
}

#[test]
fn should_let_an_embedded_owner_finish_while_a_session_waits_for_its_row() {
    // Arrange
    let (cassie, owner) = fixture();
    let waiter = cassie.create_session("tester", None);
    for sql in ["BEGIN", BUMP] {
        cassie.execute_sql(&owner, sql, vec![]).expect(sql);
    }

    // Act
    let (waiting, moved_on, committed, waited) = std::thread::scope(|scope| {
        let worker = scope.spawn(|| cassie.execute_sql(&waiter, BUMP, vec![]));
        let waiting = waits_without_worker(&cassie);
        let moved_on = cassie.execute_sql(&owner, "UPDATE held SET v = v + 1 WHERE id = 2", vec![]);
        let committed = cassie.execute_sql(&owner, "COMMIT", vec![]);
        let waited = worker.join().expect("waiting session");
        (waiting, moved_on, committed, waited)
    });
    let stored = cassie
        .execute_sql(&owner, "SELECT id, v FROM held ORDER BY id", vec![])
        .expect("stored rows");

    // Assert
    assert!(waiting, "the second writer must wait without the worker");
    moved_on.expect("the owner's next statement gets the worker");
    committed.expect("commit");
    waited.expect("the waiting session applies its update");
    assert_eq!(
        stored.rows().to_vec(),
        vec![
            vec![Value::Int64(1), Value::Int64(2)],
            vec![Value::Int64(2), Value::Int64(1)],
        ]
    );
}
