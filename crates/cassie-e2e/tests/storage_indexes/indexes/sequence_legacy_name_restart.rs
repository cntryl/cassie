//! Earlier versions stored the sequence of `"Tab".id` as `"Tab"_id_seq`, a
//! text that no SQL name reads back. Startup gives it the name of a new table's
//! sequence and keeps its numbers (#2215).

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use super::support_sql as support;

/// The name an earlier version stored.
const STORED: &str = "\"Tab\"_id_seq";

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

/// Rewrites the sequence of `"Tab".id` and every default that names it into
/// the form an earlier version stored.
fn store_as_an_earlier_version(cassie: &Cassie) {
    let mut sequence = cassie
        .midge
        .list_sequences()
        .expect("list sequences")
        .into_iter()
        .find(|sequence| sequence.owned_by.is_some())
        .expect("serial sequence");
    let current = std::mem::replace(&mut sequence.name, STORED.to_owned());
    if current != STORED {
        cassie.midge.put_sequence(&sequence).expect("put sequence");
        cassie
            .midge
            .delete_sequence(&current)
            .expect("delete sequence");
    }
    for table in ["\"Tab\"", "borrower"] {
        let mut constraints = cassie
            .midge
            .load_constraints(table)
            .expect("load constraints");
        for constraint in constraints.iter_mut().filter(|c| c.field == "id") {
            constraint.default_sequence = Some(STORED.to_owned());
            constraint.default_expression = Some(format!("nextval('{STORED}'::regclass)"));
        }
        cassie
            .midge
            .save_constraints(table, &constraints)
            .expect("save constraints");
    }
}

/// A data directory with one used number, as an earlier version left it.
fn earlier_directory(label: &str) -> String {
    let path = support::data_dir(label);
    let (cassie, session) = open(&path);
    for sql in [
        "CREATE TABLE \"Tab\" (id SERIAL, n INTEGER)",
        "CREATE TABLE borrower (id INTEGER NOT NULL, n INTEGER)",
        "INSERT INTO \"Tab\" (n) VALUES (1)",
    ] {
        let _ = run(&cassie, &session, sql);
    }
    store_as_an_earlier_version(&cassie);
    path
}

#[test]
fn should_keep_the_numbers_of_a_sequence_stored_by_an_earlier_version() {
    // Arrange
    let path = earlier_directory("legacy-sequence-numbers");

    // Act
    let (cassie, session) = open(&path);
    let found = run(
        &cassie,
        &session,
        "SELECT pg_get_serial_sequence('\"Tab\"', 'id')",
    );
    let owned = run(
        &cassie,
        &session,
        "INSERT INTO \"Tab\" (n) VALUES (2) RETURNING id",
    );
    let borrowed = run(
        &cassie,
        &session,
        "INSERT INTO borrower (n) VALUES (3) RETURNING id",
    );

    // Assert
    assert_eq!(found, [[Value::String("public.\"Tab_id_seq\"".to_owned())]]);
    assert_eq!(owned, [[Value::Int64(2)]]);
    assert_eq!(borrowed, [[Value::Int64(3)]]);
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_keep_the_new_sequence_name_after_a_second_restart() {
    // Arrange
    let path = earlier_directory("legacy-sequence-reopened");
    let (cassie, session) = open(&path);
    drop(session);
    drop(cassie);

    // Act
    let (cassie, session) = open(&path);
    let names = run(
        &cassie,
        &session,
        "SELECT relname FROM pg_class WHERE relkind = 'S'",
    );
    let next = run(&cassie, &session, "SELECT nextval('\"Tab_id_seq\"')");

    // Assert
    assert_eq!(names, [[Value::String("Tab_id_seq".to_owned())]]);
    assert_eq!(next, [[Value::Int64(2)]]);
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}
