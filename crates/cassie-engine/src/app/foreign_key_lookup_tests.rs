//! A FOREIGN KEY reference to an indexed parent key is proved by one exact
//! lookup, in the same view the referential scan reads: committed rows plus the
//! session's own staged changes.

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;

const PARENTS: u64 = 400;

fn fixture() -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    run(
        &cassie,
        &session,
        "CREATE TABLE parent (id INT PRIMARY KEY, code TEXT UNIQUE)",
    );
    run(
        &cassie,
        &session,
        "CREATE TABLE child (id INT PRIMARY KEY, parent_id INT REFERENCES parent(id))",
    );
    let values = (1..=PARENTS)
        .map(|id| format!("({id}, 'p{id}')"))
        .collect::<Vec<_>>()
        .join(", ");
    run(
        &cassie,
        &session,
        &format!("INSERT INTO parent VALUES {values}"),
    );
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    let executed = cassie.execute_sql(session, sql, vec![]);
    assert!(
        executed.is_ok(),
        "statement should succeed: {sql}: {executed:?}"
    );
}

fn scanned_entries(cassie: &Cassie, act: impl FnOnce()) -> u64 {
    let before = cassie.midge.query_scan_entries_for_diagnostics();
    act();
    cassie
        .midge
        .query_scan_entries_for_diagnostics()
        .saturating_sub(before)
}

fn is_foreign_key_violation<T>(result: &Result<T, CassieError>) -> bool {
    matches!(result, Err(CassieError::ForeignKeyViolation { .. }))
}

#[test]
fn should_prove_a_primary_key_reference_without_scanning_the_parent() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let scanned = scanned_entries(&cassie, || {
        run(&cassie, &session, "INSERT INTO child VALUES (1, 250)");
    });

    // Assert
    assert!(
        scanned < PARENTS,
        "one exact parent lookup must not scan all {PARENTS} parents; scanned {scanned}"
    );
}

#[test]
fn should_reject_a_missing_primary_key_reference_without_scanning_the_parent() {
    // Arrange
    let (cassie, session) = fixture();
    let mut result = None;

    // Act
    let scanned = scanned_entries(&cassie, || {
        result = Some(cassie.execute_sql(&session, "INSERT INTO child VALUES (1, 9999)", vec![]));
    });

    // Assert
    assert!(is_foreign_key_violation(&result.expect("insert ran")));
    assert!(scanned < PARENTS, "scanned {scanned}");
}

#[test]
fn should_accept_a_parent_staged_earlier_in_the_same_transaction() {
    // Arrange
    let (cassie, session) = fixture();
    run(&cassie, &session, "BEGIN");
    run(
        &cassie,
        &session,
        "INSERT INTO parent VALUES (9000, 'staged')",
    );

    // Act
    let inserted = cassie.execute_sql(&session, "INSERT INTO child VALUES (1, 9000)", vec![]);

    // Assert
    assert!(inserted.is_ok(), "{inserted:?}");
    run(&cassie, &session, "COMMIT");
}

#[test]
fn should_reject_a_parent_deleted_earlier_in_the_same_transaction() {
    // Arrange
    let (cassie, session) = fixture();
    run(&cassie, &session, "BEGIN");
    run(&cassie, &session, "DELETE FROM parent WHERE id = 7");

    // Act
    let inserted = cassie.execute_sql(&session, "INSERT INTO child VALUES (1, 7)", vec![]);

    // Assert
    assert!(is_foreign_key_violation(&inserted));
    run(&cassie, &session, "ROLLBACK");
}

#[test]
fn should_reject_a_parent_key_updated_away_earlier_in_the_same_transaction() {
    // Arrange
    let (cassie, session) = fixture();
    run(&cassie, &session, "BEGIN");
    run(
        &cassie,
        &session,
        "UPDATE parent SET id = 8000 WHERE id = 8",
    );

    // Act
    let new_key = cassie.execute_sql(&session, "INSERT INTO child VALUES (2, 8000)", vec![]);
    let old_key = cassie.execute_sql(&session, "INSERT INTO child VALUES (1, 8)", vec![]);

    // Assert
    assert!(is_foreign_key_violation(&old_key));
    assert!(new_key.is_ok(), "{new_key:?}");
    run(&cassie, &session, "ROLLBACK");
}

#[test]
fn should_validate_a_reference_to_a_unique_parent_column() {
    // Arrange
    let (cassie, session) = fixture();
    run(
        &cassie,
        &session,
        "CREATE TABLE tagged (id INT PRIMARY KEY, code TEXT REFERENCES parent(code))",
    );

    // Act
    let present = cassie.execute_sql(&session, "INSERT INTO tagged VALUES (1, 'p3')", vec![]);
    let missing = cassie.execute_sql(&session, "INSERT INTO tagged VALUES (2, 'zz')", vec![]);

    // Assert
    assert!(present.is_ok(), "{present:?}");
    assert!(is_foreign_key_violation(&missing));
}
