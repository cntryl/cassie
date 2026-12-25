//! A transaction that used the row of its upsert before another session took
//! the same unique key.

use crate::support_sql_fixture::sql_fixture;
use cassie::types::Value;

/// `users` has a plain unique index, whose keys are not claimed before COMMIT.
const SETUP: [&str; 3] = [
    "CREATE TABLE users (id INT PRIMARY KEY, email TEXT, seen INT)",
    "CREATE UNIQUE INDEX users_email ON users (email)",
    "CREATE TABLE logins (id INT PRIMARY KEY, user_id INT)",
];
const UPSERT: &str = "INSERT INTO users VALUES (1, 'a@example.com', 0) \
     ON CONFLICT (email) DO UPDATE SET seen = users.seen + 1 RETURNING id";
const WINNER: &str = "INSERT INTO users VALUES (2, 'a@example.com', 0)";

/// Runs the upsert and `later` in a transaction, stores the winning row beside
/// it and commits. Returns the SQLSTATE of a refused COMMIT, or the rows of
/// `check`.
fn commit_after_the_winner(later: &str, check: &str) -> Result<Vec<Vec<Value>>, String> {
    let fixture = sql_fixture("issue-upsert-race", &SETUP);
    let other = fixture.cassie.create_session("other", None);
    fixture.execute("BEGIN").expect("begin");
    let returned = fixture.rows(UPSERT);
    assert_eq!(returned, [[Value::Int64(1)]], "the provisional id");
    fixture.execute(later).expect(later);
    fixture
        .cassie
        .execute_sql(&other, WINNER, vec![])
        .expect("the other session stores the key");
    fixture
        .execute("COMMIT")
        .map(|_| fixture.rows(check))
        .map_err(|error| error.sql_state().to_owned())
}

/// Accepts a refused COMMIT, or the rows of a serial order.
fn assert_serial(outcome: &Result<Vec<Vec<Value>>, String>, serial: &[Vec<Value>]) {
    match outcome {
        Err(sql_state) => assert_eq!(sql_state, "40001"),
        Ok(rows) => assert_eq!(rows, serial, "rows after a successful COMMIT"),
    }
}

/// Refs #2102.
#[test]
fn should_not_keep_an_id_that_a_lost_upsert_returned() {
    // Arrange
    let child = "INSERT INTO logins VALUES (10, 1)";

    // Act
    let outcome = commit_after_the_winner(child, "SELECT user_id FROM logins");

    // Assert
    assert_serial(&outcome, &[vec![Value::Int64(2)]]);
}

/// Refs #2102.
#[test]
fn should_apply_a_later_update_to_the_row_that_won_the_key() {
    // Arrange
    let update = "UPDATE users SET seen = 100 WHERE id = 2";

    // Act
    let outcome = commit_after_the_winner(update, "SELECT id, seen FROM users");

    // Assert
    assert_serial(&outcome, &[vec![Value::Int64(2), Value::Int64(100)]]);
}
