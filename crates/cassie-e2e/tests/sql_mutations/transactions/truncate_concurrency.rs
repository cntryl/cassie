//! A pending transactional `TRUNCATE` never removes a concurrently
//! acknowledged write (#1921).
//!
//! The truncating transaction records each table's committed write generation
//! when its `TRUNCATE` runs. COMMIT returns `40001` and publishes nothing when
//! another writer committed to a truncated table after that point.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use cassie_runtime::CassieError;

const TENANT: &str = "tenant_1921";

fn cassie() -> Cassie {
    let cassie = super::super::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("start Cassie");
    let postgres = session(&cassie, "postgres");
    run(&cassie, &postgres, &format!("CREATE DATABASE {TENANT}"));
    for database in ["postgres", TENANT] {
        let owner = session(&cassie, database);
        for sql in [
            "CREATE TABLE victim (id INT PRIMARY KEY)",
            "INSERT INTO victim VALUES (101)",
            "CREATE TABLE parent (id INT PRIMARY KEY)",
            "INSERT INTO parent VALUES (101)",
            "CREATE TABLE child (id INT PRIMARY KEY, parent_id INT REFERENCES parent(id))",
            "CREATE TABLE claims (id INT PRIMARY KEY)",
        ] {
            run(&cassie, &owner, sql);
        }
    }
    cassie
}

fn session(cassie: &Cassie, database: &str) -> CassieSession {
    cassie.create_session("tester", Some(database.to_owned()))
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

fn ids(cassie: &Cassie, database: &str, table: &str) -> Vec<Vec<Value>> {
    let reader = session(cassie, database);
    run(
        cassie,
        &reader,
        &format!("SELECT id FROM {table} ORDER BY id"),
    )
}

fn id_rows(ids: &[i64]) -> Vec<Vec<Value>> {
    ids.iter().map(|id| vec![Value::Int64(*id)]).collect()
}

fn commit(cassie: &Cassie, session: &CassieSession) -> Result<(), CassieError> {
    cassie.execute_sql(session, "COMMIT", vec![]).map(|_| ())
}

fn assert_serialization_failure(result: Result<(), CassieError>) {
    let error = result.expect_err("COMMIT must not delete a concurrently acknowledged row");
    assert_eq!(error.sql_state(), "40001", "{error}");
}

/// Owner stages `TRUNCATE victim` and a claim; `concurrent` then commits.
fn truncate_then_concurrent(
    cassie: &Cassie,
    database: &str,
    begin: &str,
    concurrent: impl FnOnce(&CassieSession),
) -> Result<(), CassieError> {
    let owner = session(cassie, database);
    let other = session(cassie, database);
    run(cassie, &owner, begin);
    run(cassie, &owner, "TRUNCATE TABLE victim");
    run(cassie, &owner, "INSERT INTO claims VALUES (3)");
    concurrent(&other);
    commit(cassie, &owner)
}

fn concurrent_autocommit_insert(cassie: &Cassie, database: &str) -> Result<(), CassieError> {
    truncate_then_concurrent(cassie, database, "BEGIN", |other| {
        run(cassie, other, "INSERT INTO victim VALUES (200)");
    })
}

fn assert_conflict_kept_concurrent_row(
    cassie: &Cassie,
    database: &str,
    committed: Result<(), CassieError>,
) {
    assert_serialization_failure(committed);
    assert_eq!(ids(cassie, database, "victim"), id_rows(&[101, 200]));
    assert_eq!(ids(cassie, database, "claims"), id_rows(&[]));
}

#[test]
fn should_reject_commit_after_a_concurrent_autocommit_insert_in_the_default_database() {
    // Arrange
    let cassie = cassie();

    // Act
    let committed = concurrent_autocommit_insert(&cassie, "postgres");

    // Assert
    assert_conflict_kept_concurrent_row(&cassie, "postgres", committed);
}

#[test]
fn should_reject_commit_after_a_concurrent_autocommit_insert_in_a_second_database() {
    // Arrange
    let cassie = cassie();

    // Act
    let committed = concurrent_autocommit_insert(&cassie, TENANT);

    // Assert
    assert_conflict_kept_concurrent_row(&cassie, TENANT, committed);
}

#[test]
fn should_reject_commit_after_a_concurrent_transaction_commits_an_insert() {
    // Arrange
    let cassie = cassie();

    // Act
    let committed = truncate_then_concurrent(&cassie, TENANT, "BEGIN", |other| {
        run(&cassie, other, "BEGIN");
        run(&cassie, other, "INSERT INTO victim VALUES (200)");
        run(&cassie, other, "COMMIT");
    });

    // Assert
    assert_serialization_failure(committed);
    assert_eq!(ids(&cassie, TENANT, "victim"), id_rows(&[101, 200]));
    assert_eq!(ids(&cassie, TENANT, "claims"), id_rows(&[]));
}

#[test]
fn should_reject_repeatable_read_commit_after_a_concurrent_insert() {
    // Arrange
    let cassie = cassie();

    // Act
    let committed = truncate_then_concurrent(
        &cassie,
        "postgres",
        "BEGIN ISOLATION LEVEL REPEATABLE READ",
        |other| {
            run(&cassie, other, "INSERT INTO victim VALUES (200)");
        },
    );

    // Assert
    assert_serialization_failure(committed);
    assert_eq!(ids(&cassie, "postgres", "victim"), id_rows(&[101, 200]));
    assert_eq!(ids(&cassie, "postgres", "claims"), id_rows(&[]));
}

#[test]
fn should_reject_cascade_commit_after_a_concurrent_insert_into_the_referencing_table() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let other = session(&cassie, TENANT);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE parent CASCADE");
    run(&cassie, &other, "INSERT INTO child VALUES (1, 101)");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    assert_serialization_failure(committed);
    assert_eq!(ids(&cassie, TENANT, "parent"), id_rows(&[101]));
    assert_eq!(ids(&cassie, TENANT, "child"), id_rows(&[1]));
}

#[test]
fn should_truncate_a_row_committed_before_the_truncate_ran() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let other = session(&cassie, TENANT);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "INSERT INTO claims VALUES (3)");
    run(&cassie, &other, "INSERT INTO victim VALUES (200)");
    run(&cassie, &owner, "TRUNCATE TABLE victim");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    committed.expect("the row was visible to the TRUNCATE");
    assert_eq!(ids(&cassie, TENANT, "victim"), id_rows(&[]));
    assert_eq!(ids(&cassie, TENANT, "claims"), id_rows(&[3]));
}

#[test]
fn should_commit_after_a_repeated_truncate_observed_the_concurrent_row() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let other = session(&cassie, TENANT);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE victim");
    run(&cassie, &other, "INSERT INTO victim VALUES (200)");
    run(&cassie, &owner, "TRUNCATE TABLE victim");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    committed.expect("the second TRUNCATE deleted the visible row");
    assert_eq!(ids(&cassie, TENANT, "victim"), id_rows(&[]));
}

#[test]
fn should_commit_when_the_truncate_was_rolled_back_to_a_savepoint() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let other = session(&cassie, TENANT);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "INSERT INTO claims VALUES (3)");
    run(&cassie, &owner, "SAVEPOINT before_truncate");
    run(&cassie, &owner, "TRUNCATE TABLE victim");
    run(&cassie, &owner, "ROLLBACK TO SAVEPOINT before_truncate");
    run(&cassie, &other, "INSERT INTO victim VALUES (200)");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    committed.expect("no truncate is pending after the savepoint rollback");
    assert_eq!(ids(&cassie, TENANT, "victim"), id_rows(&[101, 200]));
    assert_eq!(ids(&cassie, TENANT, "claims"), id_rows(&[3]));
}

#[test]
fn should_keep_the_other_database_unaffected_by_its_own_writes() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let elsewhere = session(&cassie, "postgres");
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE victim");
    run(&cassie, &elsewhere, "INSERT INTO victim VALUES (200)");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    committed.expect("a write to the same-named table in another database is unrelated");
    assert_eq!(ids(&cassie, TENANT, "victim"), id_rows(&[]));
    assert_eq!(ids(&cassie, "postgres", "victim"), id_rows(&[101, 200]));
}

#[test]
fn should_commit_a_truncate_of_a_table_created_in_the_same_transaction() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "CREATE TABLE fresh (id INT PRIMARY KEY)");
    run(&cassie, &owner, "INSERT INTO fresh VALUES (1)");
    run(&cassie, &owner, "TRUNCATE TABLE fresh");
    run(&cassie, &owner, "INSERT INTO fresh VALUES (2)");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    committed.expect("no other session can write to an unpublished table");
    assert_eq!(ids(&cassie, TENANT, "fresh"), id_rows(&[2]));
}

#[test]
fn should_commit_a_truncate_followed_by_a_rename() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE victim");
    run(&cassie, &owner, "ALTER TABLE victim RENAME TO renamed");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    committed.expect("the renamed table was not written concurrently");
    assert_eq!(ids(&cassie, TENANT, "renamed"), id_rows(&[]));
}

#[test]
fn should_commit_a_truncate_after_unrelated_concurrent_ddl() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let other = session(&cassie, TENANT);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE victim");
    run(&cassie, &other, "CREATE TABLE unrelated (id INT)");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    committed.expect("DDL on another table does not write the truncated table");
    assert_eq!(ids(&cassie, TENANT, "victim"), id_rows(&[]));
}

#[test]
fn should_fence_a_quoted_mixed_case_table_by_its_exact_name() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let other = session(&cassie, TENANT);
    run(
        &cassie,
        &owner,
        "CREATE TABLE \"MixedCase\" (id INT PRIMARY KEY)",
    );
    run(&cassie, &owner, "INSERT INTO \"MixedCase\" VALUES (1)");
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE \"MixedCase\"");
    run(&cassie, &owner, "INSERT INTO \"MixedCase\" VALUES (2)");
    let solo = commit(&cassie, &owner);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE \"MixedCase\"");
    run(&cassie, &other, "INSERT INTO \"MixedCase\" VALUES (3)");

    // Act
    let concurrent = commit(&cassie, &owner);

    // Assert
    solo.expect("no concurrent writer touched the table");
    assert_serialization_failure(concurrent);
    assert_eq!(ids(&cassie, TENANT, "\"MixedCase\""), id_rows(&[2, 3]));
}

#[test]
fn should_reject_commit_for_a_column_table_after_a_concurrent_insert() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let other = session(&cassie, TENANT);
    run(
        &cassie,
        &owner,
        "CREATE TABLE col (id INT PRIMARY KEY, label TEXT) USING columnar",
    );
    run(&cassie, &owner, "INSERT INTO col VALUES (1, 'a')");
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE col");
    run(&cassie, &other, "INSERT INTO col VALUES (2, 'b')");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    assert_serialization_failure(committed);
    assert_eq!(ids(&cassie, TENANT, "col"), id_rows(&[1, 2]));
}

#[test]
fn should_reject_a_dropped_truncated_table_after_a_concurrent_insert() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let other = session(&cassie, TENANT);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE victim");
    run(&cassie, &owner, "DROP TABLE victim");
    run(&cassie, &other, "INSERT INTO victim VALUES (200)");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    assert_serialization_failure(committed);
    assert_eq!(ids(&cassie, TENANT, "victim"), id_rows(&[101, 200]));
}

#[test]
fn should_reject_an_altered_truncated_table_after_a_concurrent_alter() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let other = session(&cassie, TENANT);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE victim");
    run(&cassie, &owner, "ALTER TABLE victim ADD COLUMN note TEXT");
    run(
        &cassie,
        &other,
        "ALTER TABLE victim ADD COLUMN other_note TEXT",
    );

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    assert_serialization_failure(committed);
    assert_eq!(ids(&cassie, TENANT, "victim"), id_rows(&[101]));
}

#[test]
fn should_commit_a_truncated_table_recreated_in_the_same_transaction() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE victim");
    run(&cassie, &owner, "DROP TABLE victim");
    run(
        &cassie,
        &owner,
        "CREATE TABLE victim (id INT PRIMARY KEY, code TEXT UNIQUE)",
    );
    run(&cassie, &owner, "INSERT INTO victim VALUES (1, 'a')");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    committed.expect("recreated metadata replaces the range-deleted table");
    assert_eq!(ids(&cassie, TENANT, "victim"), id_rows(&[1]));
}

#[test]
fn should_reject_commit_after_a_concurrent_autocommit_copy() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie, TENANT);
    let other = session(&cassie, TENANT);
    let parsed = cassie::sql::parse_statement("COPY victim (id) FROM STDIN WITH (FORMAT csv)")
        .expect("parse COPY");
    let cassie::sql::QueryStatement::Copy(copy) = parsed.statement else {
        panic!("expected COPY statement");
    };
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE victim");
    cassie
        .copy_from_csv_stdin(&other, &copy, b"300\n")
        .expect("autocommit COPY is acknowledged");

    // Act
    let committed = commit(&cassie, &owner);

    // Assert
    assert_serialization_failure(committed);
    assert_eq!(ids(&cassie, TENANT, "victim"), id_rows(&[101, 300]));
}
