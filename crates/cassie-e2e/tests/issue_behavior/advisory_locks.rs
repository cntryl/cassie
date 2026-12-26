//! Advisory locks, held by a session or by a transaction (#2584). The answers
//! are those of `PostgreSQL` 19.

use crate::support_pgwire as wire;
use crate::support_sql_script::{on, Database, Step};
use crate::support_waiting_sessions::{limited_cassie, WaitingSession};
use crate::support_wire_sessions::with_wire_fixture;

fn first(sql: &str) -> Step {
    on("first", sql)
}

fn second(sql: &str) -> Step {
    on("second", sql)
}

/// A call of a function that returns `void`.
fn taken(step: Step) -> Step {
    step.returns(&[""])
}

fn answers(script: &[Step]) -> String {
    Database::with(&[]).differences(script)
}

/// Refs #2584.
#[test]
fn should_hold_a_session_lock_until_each_of_its_takes_is_unlocked() {
    // Arrange
    let script = [
        taken(first("SELECT pg_advisory_lock(1)")),
        taken(first("SELECT pg_advisory_lock(1)")),
        second("SELECT pg_try_advisory_lock(1)").returns(&["f"]),
        second("SELECT pg_try_advisory_lock(2)").returns(&["t"]),
        // Two INT keys are apart from the BIGINT keys.
        second("SELECT pg_try_advisory_lock(0, 1)").returns(&["t"]),
        first("SELECT pg_try_advisory_lock(0, 1)").returns(&["f"]),
        first("SELECT pg_advisory_unlock(1)").returns(&["t"]),
        second("SELECT pg_try_advisory_lock(1)").returns(&["f"]),
        first("SELECT pg_advisory_unlock(1)").returns(&["t"]),
        second("SELECT pg_try_advisory_lock(1)").returns(&["t"]),
        first("SELECT pg_advisory_unlock(1)").returns(&["f"]),
    ];

    // Act
    let differences = answers(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2584.
#[test]
fn should_release_every_session_lock_with_unlock_all() {
    // Arrange
    let script = [
        taken(first("SELECT pg_advisory_lock(1)")),
        taken(first("SELECT pg_advisory_lock(2, 3)")),
        taken(first("SELECT pg_advisory_unlock_all()")),
        second("SELECT pg_try_advisory_lock(1)").returns(&["t"]),
        second("SELECT pg_try_advisory_lock(2, 3)").returns(&["t"]),
    ];

    // Act
    let differences = answers(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2584.
#[test]
fn should_release_a_transaction_lock_when_the_transaction_ends() {
    // Arrange
    let mut script = Vec::new();
    for end in ["COMMIT", "ROLLBACK"] {
        script.extend([
            first("BEGIN").completes("BEGIN"),
            taken(first("SELECT pg_advisory_xact_lock(hashtext('a'))")),
            second("SELECT pg_try_advisory_lock(hashtext('a'))").returns(&["f"]),
            first(end).completes(end),
            second("SELECT pg_try_advisory_lock(hashtext('a'))").returns(&["t"]),
            second("SELECT pg_advisory_unlock(hashtext('a'))").returns(&["t"]),
        ]);
    }
    script.extend([
        first("BEGIN").completes("BEGIN"),
        first("SAVEPOINT before").completes("SAVEPOINT"),
        first("SELECT pg_try_advisory_xact_lock(1, 2)").returns(&["t"]),
        second("SELECT pg_try_advisory_lock(1, 2)").returns(&["f"]),
        first("ROLLBACK TO SAVEPOINT before").completes("ROLLBACK"),
        second("SELECT pg_try_advisory_lock(1, 2)").returns(&["t"]),
        // A session lock stays after a rollback.
        taken(first("SELECT pg_advisory_lock(9)")),
        first("ROLLBACK").completes("ROLLBACK"),
        second("SELECT pg_try_advisory_lock(9)").returns(&["f"]),
    ]);

    // Act
    let differences = answers(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2584.
#[test]
fn should_let_shared_locks_hold_one_key_together() {
    // Arrange
    let script = [
        taken(first("SELECT pg_advisory_lock_shared(1)")),
        second("SELECT pg_try_advisory_lock_shared(1)").returns(&["t"]),
        second("SELECT pg_advisory_unlock_shared(1)").returns(&["t"]),
        second("SELECT pg_try_advisory_lock(1)").returns(&["f"]),
        first("SELECT pg_advisory_unlock_shared(1)").returns(&["t"]),
        second("SELECT pg_try_advisory_lock(1)").returns(&["t"]),
        first("BEGIN").completes("BEGIN"),
        taken(first("SELECT pg_advisory_xact_lock_shared(2)")),
        second("SELECT pg_try_advisory_xact_lock_shared(2)").returns(&["t"]),
        second("SELECT pg_try_advisory_lock(2)").returns(&["f"]),
        first("COMMIT").completes("COMMIT"),
        second("SELECT pg_try_advisory_lock(2)").returns(&["t"]),
    ];

    // Act
    let differences = answers(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2584. The lock is never released, so the waiter can only end by its
/// limit.
#[test]
fn should_end_a_wait_for_a_lock_at_the_session_limits() {
    // Arrange
    let script = [
        taken(first("SELECT pg_advisory_lock(1)")),
        second("SET lock_timeout = 100").completes("SET"),
        second("SELECT pg_advisory_lock(1)").fails("55P03"),
        second("SET lock_timeout = 0").completes("SET"),
        second("SET statement_timeout = 100").completes("SET"),
        second("SELECT pg_advisory_lock(1)").fails("57014"),
        second("SELECT pg_try_advisory_lock(1)").returns(&["f"]),
    ];

    // Act
    let differences = answers(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2584.
#[test]
fn should_end_a_wait_for_a_lock_on_a_cancel_request() {
    let cassie = limited_cassie(4);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        // Arrange
        let server = wire::spawn_server(cassie.clone()).await;
        let mut holder = WaitingSession::connect(server.addr).await;
        let mut waiter = WaitingSession::connect(server.addr).await;
        let held = holder.run("SELECT pg_advisory_lock(1)").await;
        assert_eq!(wire::error_code(&held), None);
        waiter
            .send(vec![wire::simple_query_frame("SELECT pg_advisory_lock(1)")])
            .await;

        // Act
        let canceled = waiter.cancel().await;

        // Assert
        assert_eq!(wire::error_code(&canceled).as_deref(), Some("57014"));
    });
}

/// Refs #2584.
#[test]
fn should_release_the_locks_of_a_session_whose_connection_is_lost() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut holder = fixture.connect().await;
        let mut waiter = fixture.connect().await;
        holder.rows("SELECT pg_advisory_lock(1)").await;
        // Ends the wait with an error if the lock is never released.
        waiter.rows("SET statement_timeout = 5000").await;

        // Act
        drop(holder);
        let frames = waiter.frames("SELECT pg_advisory_lock(1)").await;

        // Assert
        assert_eq!(wire::error_code(&frames), None);
    });
}

/// Refs #2584.
#[test]
fn should_refuse_one_of_two_transactions_that_wait_for_each_other() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut left = fixture.connect().await;
        let mut right = fixture.connect().await;
        for (session, key) in [(&mut left, 1), (&mut right, 2)] {
            session.rows("BEGIN").await;
            session
                .rows(&format!("SELECT pg_advisory_xact_lock({key})"))
                .await;
        }

        // Act
        let (left, right) = tokio::join!(
            async {
                let frames = left.frames("SELECT pg_advisory_xact_lock(2)").await;
                left.frames("ROLLBACK").await;
                wire::error_code(&frames)
            },
            async {
                let frames = right.frames("SELECT pg_advisory_xact_lock(1)").await;
                right.frames("ROLLBACK").await;
                wire::error_code(&frames)
            }
        );

        // Assert
        let mut codes = [left, right];
        codes.sort();
        assert_eq!(codes, [None, Some("40P01".to_owned())]);
    });
}
