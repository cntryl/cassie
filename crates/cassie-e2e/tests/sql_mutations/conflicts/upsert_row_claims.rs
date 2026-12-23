//! Concurrent writers of one row, of which at least one is an upsert. Every
//! writer adds one to `n`, whichever unique key its conflict was found by.

use super::support_sql as support;
use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use std::sync::Arc;

const BY_ID: &str = "INSERT INTO c VALUES (1, 1, 1001, 7.5) \
     ON CONFLICT (id) DO UPDATE SET n = c.n + excluded.n";
const BY_UNIQUE: &str = "INSERT INTO c VALUES (1, 1, 1001, 7.5) \
     ON CONFLICT (u) DO UPDATE SET n = c.n + excluded.n";
const BY_NUMERIC: &str = "INSERT INTO c VALUES (1, 1, 1001, 7.5) \
     ON CONFLICT (d) DO UPDATE SET n = c.n + 1";
const BY_CONSTRAINT: &str = "INSERT INTO c VALUES (1, 1, 1001, 7.5) \
     ON CONFLICT ON CONSTRAINT c_u_key DO UPDATE SET n = c.n + 1";
const EVERY_COLUMN: &str = "INSERT INTO c VALUES (1, 1, 1001, 7.5) \
     ON CONFLICT (id) DO UPDATE SET id = excluded.id, u = excluded.u, n = c.n + 1";
const UPDATE: &str = "UPDATE c SET n = n + 1 WHERE id = 1";
const UPDATE_ALL: &str = "UPDATE c SET n = n + 1";

struct Fixture {
    cassie: Arc<Cassie>,
    first: CassieSession,
    second: CassieSession,
}

fn fixture() -> Fixture {
    let cassie = Arc::new(support::new_in_memory_cassie().expect("cassie"));
    cassie.startup().expect("startup");
    let first = cassie.create_session("tester", None);
    let second = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE c (id BIGINT PRIMARY KEY, n BIGINT, u BIGINT CONSTRAINT c_u_key UNIQUE, \
         d NUMERIC(10, 2) UNIQUE)",
        "INSERT INTO c VALUES (1, 0, 1001, 7.5), (2, 0, 1002, 8.5)",
    ] {
        cassie.execute_sql(&first, sql, vec![]).expect(sql);
    }
    Fixture {
        cassie,
        first,
        second,
    }
}

impl Fixture {
    fn run(&self, session: &CassieSession, sql: &str) {
        self.cassie.execute_sql(session, sql, vec![]).expect(sql);
    }

    /// Runs `statement` while the transaction of the first session is open,
    /// and ends that transaction once the statement waits for it.
    fn finish_beside(&self, statement: &str, end: &str) -> Result<(), String> {
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| self.cassie.execute_sql(&self.second, statement, vec![]));
            while !worker.is_finished() && self.waiting() == 0 {
                std::thread::yield_now();
            }
            self.run(&self.first, end);
            let result = worker.join().expect("worker");
            result.map(|_| ()).map_err(|error| error.to_string())
        })
    }

    fn waiting(&self) -> u64 {
        let waiting = &self.cassie.metrics()["transactions"]["unique_waiters"];
        waiting.as_u64().expect("waiting writers")
    }

    /// `n` of the row after both writers of each pair.
    fn sums(&self, pairs: &[(&str, &str)], end: &str) -> Vec<String> {
        pairs
            .iter()
            .map(|(first, second)| {
                self.run(&self.first, "UPDATE c SET n = 0");
                self.run(&self.first, "BEGIN");
                self.run(&self.first, first);
                let finished = self.finish_beside(second, end);
                match finished {
                    Ok(()) => format!("{:?}", self.value("SELECT n FROM c WHERE id = 1")),
                    Err(error) => error,
                }
            })
            .collect()
    }

    fn value(&self, sql: &str) -> Value {
        let result = self.cassie.execute_sql(&self.first, sql, vec![]);
        result.expect(sql).rows()[0][0].clone()
    }
}

#[test]
fn should_add_both_upserts_that_find_the_row_by_different_keys() {
    // Arrange
    let fixture = fixture();
    let pairs = [
        (BY_ID, BY_UNIQUE),
        (BY_UNIQUE, BY_ID),
        (BY_ID, BY_NUMERIC),
        (BY_NUMERIC, BY_NUMERIC),
        (BY_CONSTRAINT, BY_ID),
        (BY_ID, EVERY_COLUMN),
        (EVERY_COLUMN, BY_ID),
        (EVERY_COLUMN, EVERY_COLUMN),
    ];

    // Act
    let sums = fixture.sums(&pairs, "COMMIT");

    // Assert
    assert_eq!(sums, vec!["Int64(2)"; pairs.len()]);
}

#[test]
fn should_add_an_upsert_beside_an_update_of_the_same_row() {
    // Arrange
    let fixture = fixture();
    let pairs = [
        (BY_ID, UPDATE),
        (BY_UNIQUE, UPDATE_ALL),
        (BY_NUMERIC, UPDATE),
        (EVERY_COLUMN, UPDATE),
        (UPDATE, BY_ID),
        (UPDATE, EVERY_COLUMN),
        (UPDATE_ALL, BY_NUMERIC),
    ];

    // Act
    let sums = fixture.sums(&pairs, "COMMIT");

    // Assert
    assert_eq!(sums, vec!["Int64(2)"; pairs.len()]);
}

#[test]
fn should_forget_an_upsert_that_was_rolled_back() {
    // Arrange
    let fixture = fixture();
    let pairs = [
        (BY_ID, BY_UNIQUE),
        (EVERY_COLUMN, UPDATE),
        (UPDATE, EVERY_COLUMN),
    ];

    // Act
    let sums = fixture.sums(&pairs, "ROLLBACK");

    // Assert
    assert_eq!(sums, vec!["Int64(1)"; pairs.len()]);
}

#[test]
fn should_release_the_row_with_the_savepoint_that_upserted_it() {
    // Arrange
    let fixture = fixture();
    for sql in ["BEGIN", "SAVEPOINT s", BY_ID, "ROLLBACK TO s"] {
        fixture.run(&fixture.first, sql);
    }

    // Act
    fixture.run(&fixture.second, BY_UNIQUE);
    fixture.run(&fixture.first, BY_UNIQUE);
    fixture.run(&fixture.first, "COMMIT");

    // Assert
    assert_eq!(
        fixture.value("SELECT n FROM c WHERE id = 1"),
        Value::Int64(2)
    );
}

#[test]
fn should_wait_for_a_new_row_that_holds_another_unique_key() {
    // Arrange
    let fixture = fixture();
    fixture.run(&fixture.first, "BEGIN");
    fixture.run(
        &fixture.first,
        "INSERT INTO c VALUES (3, 1, 1003, 9.5) ON CONFLICT (id) DO UPDATE SET n = c.n + 1",
    );

    // Act
    let finished = fixture.finish_beside(
        "INSERT INTO c VALUES (4, 1, 1003, 9.5) ON CONFLICT (u) DO UPDATE SET n = c.n + 1",
        "COMMIT",
    );

    // Assert
    assert_eq!(finished, Ok(()));
    assert_eq!(
        fixture.value("SELECT n FROM c WHERE u = 1003"),
        Value::Int64(2)
    );
}

#[test]
fn should_report_a_deadlock_between_upserts_in_opposite_order() {
    // Arrange
    let fixture = fixture();
    let other = "INSERT INTO c VALUES (2, 1, 1002, 8.5) ON CONFLICT (id) DO UPDATE SET n = c.n + 1";
    for (session, sql) in [
        (&fixture.first, "BEGIN"),
        (&fixture.first, BY_ID),
        (&fixture.second, "BEGIN"),
        (&fixture.second, other),
    ] {
        fixture.run(session, sql);
    }

    // Act
    let states = std::thread::scope(|scope| {
        let (writers, second) = (&fixture, &fixture.second);
        let end = move |session: &CassieSession, sql: &str| {
            let result = writers.cassie.execute_sql(session, sql, vec![]);
            writers.run(session, "ROLLBACK");
            result.err().map(|error| error.sql_state().to_owned())
        };
        let waiting = scope.spawn(move || end(second, BY_UNIQUE));
        while fixture.waiting() == 0 {
            assert!(!waiting.is_finished(), "the row has another owner");
            std::thread::yield_now();
        }
        [end(&fixture.first, other), waiting.join().expect("worker")]
    });

    // Assert
    assert_eq!(states, [Some("40P01".to_owned()), None]);
}
