//! A write that waited for another transaction fails when the schema changed
//! under it, and only then (#2119).

use super::support_pgwire as wire;
use super::support_pgwire_cancel_session::scalar;
use super::support_waiting_sessions::{limited_cassie, reaches, WaitingSession};
use std::future::Future;

const SETUP: [&str; 7] = [
    "CREATE DOMAIN amount AS INT CHECK (VALUE > -100)",
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE pairs (a INT, b INT, v INT)",
    "CREATE UNIQUE INDEX pairs_key ON pairs (a, b)",
    "CREATE TABLE priced (id INT PRIMARY KEY, v amount)",
    "INSERT INTO pairs VALUES (1, 1, 0)",
    "INSERT INTO priced VALUES (1, 0)",
];
/// What the owner writes: key 7 of `held` and of `priced`, and every row that
/// was there before.
const HOLD: [&str; 5] = [
    "BEGIN",
    "INSERT INTO held VALUES (7, 1)",
    "UPDATE pairs SET v = 1",
    "UPDATE priced SET v = 1",
    "INSERT INTO priced VALUES (7, 1)",
];
const UNRELATED: &str = "CREATE TABLE added (id INT)";

const UPSERT_HELD: &str = "INSERT INTO held VALUES (7, 5) \
     ON CONFLICT (id) DO UPDATE SET v = held.v + excluded.v";
const UPSERT_PAIR: &str = "INSERT INTO pairs VALUES (1, 1, 5) \
     ON CONFLICT (b, a) DO UPDATE SET v = pairs.v + excluded.v";
const UPSERT_PRICED: &str = "INSERT INTO priced VALUES (7, 5) \
     ON CONFLICT (id) DO UPDATE SET v = priced.v + excluded.v";
const UPDATE_PRICED: &str = "UPDATE priced SET v = v + 5 WHERE id = 1";

const HELD: &str = "SELECT v FROM held";
const PAIR: &str = "SELECT v FROM pairs";
const NEW_PRICE: &str = "SELECT v FROM priced WHERE id = 7";
const OLD_PRICE: &str = "SELECT v FROM priced WHERE id = 1";

fn run<Output>(scenario: impl Future<Output = Output>) -> Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime")
        .block_on(scenario)
}

/// Runs `write` into a row or key of the owner, publishes `change` once it
/// waits and ends the owner with `end`. Returns the reply to `write` and what
/// `read` finds afterwards.
fn change_during_wait(
    write: &str,
    change: &str,
    (end, read): (&str, &str),
) -> (Option<String>, Option<String>) {
    run(async {
        let cassie = limited_cassie(2);
        let addr = wire::spawn_server(cassie.clone()).await.addr;
        let mut owner = WaitingSession::connect(addr).await;
        for sql in SETUP.iter().chain(&HOLD) {
            assert_eq!(wire::error_code(&owner.run(sql).await), None, "{sql}");
        }
        let mut waiter = WaitingSession::connect(addr).await;
        waiter.send(vec![wire::simple_query_frame(write)]).await;
        let blocked =
            reaches(|| cassie.metrics()["transactions"]["unique_waiters"].as_u64() == Some(1));
        assert!(blocked.await, "the write must wait: {write}");
        let mut other = WaitingSession::connect(addr).await;
        let changed = wire::error_code(&other.run(change).await);
        assert_eq!(changed, None, "{change}");
        assert_eq!(wire::error_code(&owner.run(end).await), None, "{end}");
        let reply = wire::error_code(&waiter.answer().await);
        (reply, scalar(&owner.run(read).await))
    })
}

/// Expected values are those of `PostgreSQL` 18.6 for the same steps.
#[test]
fn should_finish_a_waiting_write_beside_an_unrelated_schema_change() {
    // Arrange
    let cases = [
        (UPSERT_HELD, HELD, "5", "6"),
        (
            "INSERT INTO held VALUES (7, 5) ON CONFLICT ON CONSTRAINT held_pkey \
             DO UPDATE SET v = held.v + excluded.v RETURNING v",
            HELD,
            "5",
            "6",
        ),
        (
            "INSERT INTO held VALUES (7, 5) ON CONFLICT (id) DO NOTHING",
            HELD,
            "5",
            "1",
        ),
        (
            "INSERT INTO held VALUES (7, 5) ON CONFLICT DO NOTHING",
            HELD,
            "5",
            "1",
        ),
        (UPSERT_PAIR, PAIR, "5", "6"),
        (UPSERT_PRICED, NEW_PRICE, "5", "6"),
        (UPDATE_PRICED, OLD_PRICE, "5", "6"),
        (
            "MERGE INTO priced USING (VALUES (1)) s (id) ON priced.id = s.id \
             WHEN MATCHED THEN UPDATE SET v = priced.v + 5",
            OLD_PRICE,
            "5",
            "6",
        ),
    ];

    // Act
    let outcomes = cases.map(|(write, read, _, _)| {
        ["ROLLBACK", "COMMIT"].map(|end| change_during_wait(write, UNRELATED, (end, read)))
    });

    // Assert
    for ((write, _, rolled_back, committed), outcome) in cases.into_iter().zip(outcomes) {
        let expected = [rolled_back, committed].map(|value| (None, Some(value.to_owned())));
        assert_eq!(outcome, expected, "{write}");
    }
}

#[test]
fn should_refuse_a_waiting_write_whose_arbiter_or_columns_changed() {
    // Arrange
    let smaller = "ALTER DOMAIN amount ADD CONSTRAINT small CHECK (VALUE < 3)";
    let cases = [
        (
            UPSERT_HELD,
            "ALTER TABLE held ADD COLUMN added INT",
            HELD,
            None,
        ),
        (UPSERT_PAIR, "DROP INDEX pairs_key", PAIR, Some("0")),
        (
            UPSERT_PAIR,
            "ALTER INDEX pairs_key RENAME TO pairs_id",
            PAIR,
            Some("0"),
        ),
        (UPSERT_PRICED, smaller, NEW_PRICE, None),
        (UPDATE_PRICED, smaller, OLD_PRICE, Some("0")),
    ];

    // Act
    let outcomes =
        cases.map(|(write, change, read, _)| change_during_wait(write, change, ("ROLLBACK", read)));

    // Assert
    for ((write, change, _, stored), outcome) in cases.into_iter().zip(outcomes) {
        let expected = (Some("40001".to_owned()), stored.map(str::to_owned));
        assert_eq!(outcome, expected, "{write}; {change}");
    }
}
