//! A procedure body cannot be `CREATE TABLE ... AS`: the `CALL` that runs it
//! would wait for itself until it timed out (#2164). `CREATE PROCEDURE` says
//! so, and a `CALL` of a procedure stored by an earlier version does too. The
//! `IF NOT EXISTS` form is accepted and runs while its table is there.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const SOURCE: &str = "CREATE TABLE source (id INT PRIMARY KEY)";
const KEEPING_PROCEDURE: &str = "CREATE PROCEDURE copy_it() AS \
    'CREATE TABLE IF NOT EXISTS copy AS SELECT id FROM source'";

fn table_exists(fixture: &SqlFixture, table: &str) -> bool {
    fixture.execute(&format!("SELECT * FROM {table}")).is_ok()
}

#[test]
fn should_refuse_a_procedure_body_that_creates_a_table_from_a_query() {
    // Arrange
    let fixture = sql_fixture("procedure-ctas-refused", &[SOURCE]);
    let bodies = [
        "CREATE TABLE copy AS SELECT id FROM source",
        "CREATE TABLE copy AS SELECT id FROM source WITH NO DATA",
    ];

    // Act
    let states = bodies.map(|body| {
        fixture
            .error(&format!("CREATE PROCEDURE copy_it() AS \"{body}\""))
            .sql_state()
            .to_owned()
    });
    let call = fixture.execute("CALL copy_it()");

    // Assert
    assert_eq!(states, ["0A000", "0A000"]);
    assert!(call.is_err(), "no procedure was stored");
}

#[test]
fn should_refuse_to_run_a_stored_body_that_creates_a_table_from_a_query() {
    // Arrange: the deadline ends the call that would otherwise wait for itself.
    let fixture = sql_fixture(
        "procedure-ctas-stored",
        &[
            SOURCE,
            "CREATE PROCEDURE copy_it() AS 'SELECT id FROM source'",
            "SET statement_timeout = 2000",
        ],
    );
    let catalog = &fixture.cassie.catalog;
    let mut stored = catalog.get_procedure("copy_it").expect("stored");
    stored.body = "CREATE TABLE copy AS SELECT id FROM source".to_owned();
    fixture.cassie.midge.put_procedure(&stored).expect("store");
    catalog.register_procedure(stored);

    // Act
    let error = fixture.error("CALL copy_it()").to_string();

    // Assert
    assert!(
        error.contains("CREATE TABLE AS is not supported inside a procedure"),
        "{error}"
    );
    assert!(!table_exists(&fixture, "copy"));
}

#[test]
fn should_fail_at_once_when_a_kept_table_is_missing() {
    // Arrange: the deadline ends a call that would wait for itself.
    let fixture = sql_fixture(
        "procedure-ctas-missing",
        &[SOURCE, KEEPING_PROCEDURE, "SET statement_timeout = 2000"],
    );

    // Act
    let error = fixture.error("CALL copy_it()").to_string();

    // Assert
    assert!(
        error.contains("CREATE TABLE AS is not supported inside a procedure"),
        "{error}"
    );
    assert!(!table_exists(&fixture, "copy"));
}

// Control: with IF NOT EXISTS the body does nothing when the table is there.
#[test]
fn should_run_a_body_that_keeps_an_existing_table() {
    // Arrange
    let fixture = sql_fixture(
        "procedure-ctas-existing",
        &[SOURCE, "CREATE TABLE copy (id INT)"],
    );

    // Act
    let created = fixture.execute(KEEPING_PROCEDURE);
    let call = fixture.execute("CALL copy_it()");

    // Assert
    assert!(created.is_ok() && call.is_ok(), "{created:?} {call:?}");
}

// Control: a plain CREATE TABLE still runs from a procedure.
#[test]
fn should_run_a_procedure_body_that_creates_a_table() {
    // Arrange
    let fixture = sql_fixture(
        "procedure-create-table",
        &["CREATE PROCEDURE make_it() AS 'CREATE TABLE made (id INT)'"],
    );

    // Act
    fixture.execute("CALL make_it()").expect("call");

    // Assert
    assert!(table_exists(&fixture, "made"));
}
