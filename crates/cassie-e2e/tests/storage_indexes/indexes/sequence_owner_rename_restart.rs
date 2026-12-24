//! The new owner of a renamed column's sequence is stored, inside and outside
//! a transaction.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use super::support_sql as support;

fn open(path: &str) -> (Cassie, CassieSession) {
    let cassie = support::new_local_cassie(path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

#[test]
fn should_keep_the_new_owner_of_a_sequence_after_a_restart() {
    // Arrange
    let path = support::data_dir("sequence-owner-rename-restart");
    let (cassie, session) = open(&path);
    for sql in [
        "CREATE TABLE plain (a SERIAL, v INTEGER)",
        "ALTER TABLE plain RENAME COLUMN a TO b",
        "CREATE TABLE staged (a SERIAL, v INTEGER)",
        "BEGIN",
        "ALTER TABLE staged RENAME COLUMN a TO b",
        "INSERT INTO staged (v) VALUES (1)",
        "COMMIT",
    ] {
        let _ = run(&cassie, &session, sql);
    }
    drop(session);
    drop(cassie);

    // Act
    let (cassie, session) = open(&path);
    let plain = run(
        &cassie,
        &session,
        "SELECT pg_get_serial_sequence('plain', 'b')",
    );
    let staged = run(
        &cassie,
        &session,
        "SELECT pg_get_serial_sequence('staged', 'b')",
    );
    let _ = run(&cassie, &session, "INSERT INTO staged (v) VALUES (2)");
    let numbers = run(&cassie, &session, "SELECT b FROM staged ORDER BY v");

    // Assert
    assert!(matches!(plain[0][0], Value::String(_)), "{plain:?}");
    assert!(matches!(staged[0][0], Value::String(_)), "{staged:?}");
    assert_eq!(numbers, [[Value::Int64(1)], [Value::Int64(2)]]);
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_keep_a_sequence_detached_after_a_restart() {
    // Arrange
    let path = support::data_dir("sequence-detach-restart");
    let (cassie, session) = open(&path);
    for sql in [
        "CREATE TABLE a (id SERIAL, v INTEGER)",
        "INSERT INTO a (v) VALUES (1)",
        "ALTER SEQUENCE a_id_seq OWNED BY NONE",
    ] {
        let _ = run(&cassie, &session, sql);
    }
    drop(session);
    drop(cassie);

    // Act
    let (cassie, session) = open(&path);
    let _ = run(&cassie, &session, "DROP TABLE a");
    let next = run(&cassie, &session, "SELECT nextval('a_id_seq')");

    // Assert
    assert!(
        matches!(next[0][0], Value::Int64(number) if number > 1),
        "{next:?}"
    );
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}
