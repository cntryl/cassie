//! `OWNED BY` names a column that the table has (#2196). Codes are
//! PostgreSQL 18.6's.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const TABLE: &str = "CREATE TABLE t (id INT, \"Mixed\" INT)";

fn state(fixture: &SqlFixture, sql: &str) -> &'static str {
    match fixture.execute(sql) {
        Ok(_) => "accepted",
        Err(error) => error.sql_state(),
    }
}

fn sequences(fixture: &SqlFixture) -> usize {
    fixture
        .rows("SELECT relname FROM pg_class WHERE relkind = 'S'")
        .len()
}

#[test]
fn should_refuse_an_owner_column_that_the_table_lacks() {
    // Arrange
    let fixture = sql_fixture("sequence-owner-missing", &[TABLE, "CREATE SEQUENCE s"]);

    // Act
    let states = [
        "CREATE SEQUENCE a OWNED BY t.nothing",
        "CREATE SEQUENCE b OWNED BY t.mixed",
        "ALTER SEQUENCE s OWNED BY t.nothing",
    ]
    .map(|sql| state(&fixture, sql));

    // Assert
    assert_eq!(states, ["42703"; 3]);
    assert_eq!(sequences(&fixture), 1);
}

#[test]
fn should_keep_the_previous_owner_when_the_new_column_is_missing() {
    // Arrange
    let fixture = sql_fixture(
        "sequence-owner-previous",
        &[TABLE, "CREATE SEQUENCE s OWNED BY t.id"],
    );

    // Act
    let refused = state(&fixture, "ALTER SEQUENCE s OWNED BY t.nothing");
    let dropped = state(&fixture, "ALTER TABLE t DROP COLUMN id");

    // Assert
    assert_eq!((refused, dropped), ("42703", "accepted"));
    assert_eq!(sequences(&fixture), 0);
}

#[test]
fn should_skip_the_owner_of_a_sequence_statement_that_does_nothing() {
    // Arrange
    let fixture = sql_fixture("sequence-owner-skipped", &[TABLE, "CREATE SEQUENCE s"]);

    // Act
    let states = [
        "CREATE SEQUENCE IF NOT EXISTS s OWNED BY t.nothing",
        "ALTER SEQUENCE IF EXISTS missing OWNED BY t.nothing",
    ]
    .map(|sql| state(&fixture, sql));

    // Assert
    assert_eq!(states, ["accepted"; 2]);
}

#[test]
fn should_record_an_owner_under_the_declared_column_name() {
    // Arrange
    let fixture = sql_fixture("sequence-owner-spelling", &[TABLE]);

    // Act
    let created = state(&fixture, "CREATE SEQUENCE s OWNED BY t.ID");
    let owned = fixture.rows("SELECT pg_get_serial_sequence('t', 'id')");

    // Assert
    assert_eq!(created, "accepted");
    assert!(
        matches!(owned.as_slice(), [row] if matches!(row[0], Value::String(_))),
        "{owned:?}"
    );
}

#[test]
fn should_accept_the_columns_that_a_relation_has_as_owners() {
    // Arrange
    let fixture = sql_fixture(
        "sequence-owner-accepted",
        &[TABLE, "CREATE VIEW v AS SELECT id FROM t"],
    );

    // Act
    let states = [
        "CREATE SEQUENCE a OWNED BY t.\"Mixed\"",
        "CREATE SEQUENCE b OWNED BY v.id",
        "ALTER SEQUENCE b OWNED BY t.id",
    ]
    .map(|sql| state(&fixture, sql));

    // Assert
    assert_eq!(states, ["accepted"; 3]);
}
