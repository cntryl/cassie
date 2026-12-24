//! A clock default in a character column stores the text that a cast of the
//! clock gives, as `PostgreSQL` does (#2124).

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::sql::ast::{CopyFormat, CopyStatement};
use cassie::types::Value;

/// A zone whose offset is the same all year.
const ZONE: &str = "SET TIME ZONE 'Etc/GMT+12'";

fn run(fixture: &SqlFixture, sql: &str) {
    fixture
        .execute(sql)
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn clock_table(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            ZONE,
            "CREATE TABLE d (id INT, a TEXT DEFAULT now(), b VARCHAR DEFAULT CURRENT_TIMESTAMP, \
             c CHAR(40) DEFAULT CURRENT_DATE, e NAME DEFAULT LOCALTIMESTAMP, \
             f VARCHAR(40) DEFAULT LOCALTIMESTAMP)",
        ],
    )
}

#[test]
fn should_store_the_text_of_the_cast_clock_for_inserted_rows() {
    // Arrange
    let fixture = clock_table("issue-2124-insert");
    let copy = CopyStatement {
        table: "d".to_string(),
        columns: vec!["id".to_string()],
        format: CopyFormat::Csv,
        header: false,
    };

    // Act
    run(&fixture, "BEGIN");
    run(&fixture, "INSERT INTO d (id) VALUES (1)");
    fixture
        .cassie
        .copy_from_csv_stdin(&fixture.session, &copy, b"2\n")
        .expect("copy a row");
    let matching = fixture.rows(
        "SELECT COUNT(*) FROM d WHERE a = now()::text AND b = CURRENT_TIMESTAMP::text \
         AND c = CURRENT_DATE::text AND e = LOCALTIMESTAMP::text AND f = LOCALTIMESTAMP::text",
    );

    // Assert
    assert_eq!(matching, [[Value::Int64(2)]]);
}

#[test]
fn should_backfill_an_added_text_column_with_the_session_text() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2124-add-column",
        &[ZONE, "CREATE TABLE d (id INT)", "INSERT INTO d VALUES (1)"],
    );

    // Act
    run(&fixture, "ALTER TABLE d ADD COLUMN a TEXT DEFAULT now()");
    run(
        &fixture,
        "ALTER TABLE d ADD COLUMN e NAME DEFAULT LOCALTIMESTAMP",
    );
    let shaped = fixture
        .rows("SELECT a LIKE '____-__-__ __:__:__%-12', e LIKE '____-__-__ __:__:__%' FROM d");

    // Assert
    assert_eq!(shaped, [[Value::Bool(true), Value::Bool(true)]]);
}

#[test]
fn should_refuse_a_clock_text_that_is_too_long_for_its_column() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2124-too-long",
        &[
            "CREATE TABLE short_char (id INT, a CHAR(4) DEFAULT CURRENT_DATE)",
            "CREATE TABLE short_varchar (id INT, a VARCHAR(10) DEFAULT now())",
        ],
    );

    // Act
    let fixed = fixture.execute("INSERT INTO short_char (id) VALUES (1)");
    let varying = fixture.execute("INSERT INTO short_varchar (id) VALUES (1)");

    // Assert
    for refused in [fixed, varying] {
        let error = refused.expect_err("the text does not fit");
        assert!(error.to_string().contains("too long"), "{error}");
    }
}
