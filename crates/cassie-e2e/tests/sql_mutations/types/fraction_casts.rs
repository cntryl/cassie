//! A constant with a fraction that is cast to an integer type is rounded, half
//! away from zero for a `numeric` constant (#2341, `PostgreSQL` 18.6).

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn empty(label: &str) -> SqlFixture {
    sql_fixture(label, &[])
}

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        if let Err(error) = fixture.execute(sql) {
            panic!("{sql}: {error}");
        }
    }
}

/// The cells of the rows of `sql`, one line for each row.
fn lines(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    fixture
        .rows(sql)
        .into_iter()
        .map(|row| {
            row.iter()
                .map(|value| match value {
                    Value::Null => "NULL".to_owned(),
                    Value::Int64(number) => number.to_string(),
                    Value::String(text) => text.clone(),
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn states(fixture: &SqlFixture, statements: &[&str]) -> Vec<String> {
    statements
        .iter()
        .map(|sql| match fixture.execute(sql) {
            Ok(_) => format!("{sql}: ran"),
            Err(error) => format!("{sql}: {}", error.sql_state()),
        })
        .collect()
}

fn expected_states(statements: &[&str], state: &str) -> Vec<String> {
    statements
        .iter()
        .map(|sql| format!("{sql}: {state}"))
        .collect()
}

#[test]
fn should_round_a_constant_with_a_fraction_in_a_query() {
    // Arrange
    let fixture = empty("fraction-casts-query");

    // Act
    let rounded = lines(
        &fixture,
        "SELECT 2.5::int, CAST(-2.5 AS INT), CAST(-0.5 AS SMALLINT), CAST(2.4 AS BIGINT), \
         -2.5::int, (-2.5)::int, CAST(2147483647.4 AS INT), 1.5e1::int",
    );

    // Assert
    assert_eq!(rounded, ["3 -3 -1 2 -3 -3 2147483647 15"]);
}

#[test]
fn should_report_a_constant_that_no_integer_type_can_hold() {
    // Arrange
    let fixture = empty("fraction-casts-range");
    let statements = [
        "SELECT CAST(2147483647.5 AS INT)",
        "SELECT CAST(-32768.5 AS SMALLINT)",
        "SELECT CAST(1e400 AS BIGINT)",
    ];

    // Act
    let refused = states(&fixture, &statements);

    // Assert
    assert_eq!(refused, expected_states(&statements, "22003"));
}

#[test]
fn should_round_each_element_of_a_cast_array_constructor() {
    // Arrange
    let fixture = sql_fixture(
        "fraction-casts-arrays",
        &[
            "CREATE TABLE readings (x FLOAT, m NUMERIC)",
            "INSERT INTO readings VALUES (2.5, 2.5)",
        ],
    );

    // Act
    let constants = lines(
        &fixture,
        "SELECT CAST(CAST(ARRAY[2.5::float8, -2.5] AS INT[]) AS TEXT), \
         CAST(CAST(ARRAY[[2.5::float8, -2.5]] AS SMALLINT[]) AS TEXT)",
    );
    let columns = lines(
        &fixture,
        "SELECT CAST(CAST(ARRAY[x, -2.5, m] AS BIGINT[]) AS TEXT) FROM readings",
    );

    // Assert
    assert_eq!(constants, ["{2,-3} {{2,-3}}"]);
    assert_eq!(columns, ["{2,-3,3}"]);
}

#[test]
fn should_write_a_rounded_constant() {
    // Arrange
    let fixture = sql_fixture(
        "fraction-casts-writes",
        &["CREATE TABLE writes (id INT PRIMARY KEY, n INT, a INT[])"],
    );

    // Act
    run(
        &fixture,
        &[
            "INSERT INTO writes (id) VALUES (CAST(-2.5 AS INT))",
            "INSERT INTO writes (id, n, a) VALUES \
             (2.5::int, 4.5::bigint, CAST(ARRAY[2.5::float8, -2.5] AS INT[]))",
            "UPDATE writes SET n = CAST(-1.5 AS INT) WHERE id = -3",
        ],
    );
    let stored = lines(
        &fixture,
        "SELECT id, n, CAST(a AS TEXT) FROM writes ORDER BY id",
    );
    let found = lines(&fixture, "SELECT id FROM writes WHERE n = 4.5::int");

    // Assert
    assert_eq!(stored, ["-3 -2 NULL", "3 5 {2,-3}"]);
    assert_eq!(found, ["3"]);
}

#[test]
fn should_give_a_column_default_the_value_of_its_cast() {
    // Arrange
    let fixture = empty("fraction-casts-defaults");

    // Act
    run(
        &fixture,
        &[
            "CREATE TABLE defaults (id INT PRIMARY KEY, \
             n INT DEFAULT CAST(2.5 AS INT), m INT DEFAULT -2.5::int, \
             o INT DEFAULT 2.5::float8, p INT DEFAULT CAST(-3.5 AS FLOAT), \
             q FLOAT DEFAULT 2.5::int, s TEXT DEFAULT 2.5::int, \
             t BIGINT DEFAULT CAST(1.5::real AS BIGINT))",
            "INSERT INTO defaults (id) VALUES (1)",
            "ALTER TABLE defaults ADD COLUMN u INT DEFAULT 6.5::real",
            "ALTER TABLE defaults ALTER COLUMN n SET DEFAULT CAST(3.5 AS SMALLINT)",
            "INSERT INTO defaults (id) VALUES (2)",
        ],
    );
    let stored = lines(
        &fixture,
        "SELECT id, n, m, o, p, CAST(q AS TEXT), s, t, u FROM defaults ORDER BY id",
    );

    // Assert
    assert_eq!(stored, ["1 3 -3 2 -4 3 3 2 6", "2 4 -3 2 -4 3 3 2 6"]);
}

#[test]
fn should_use_a_rounded_constant_in_an_index_predicate() {
    // Arrange
    let fixture = sql_fixture(
        "fraction-casts-index",
        &[
            "CREATE TABLE indexed (id INT PRIMARY KEY, n INT)",
            "INSERT INTO indexed VALUES (1, 1), (2, 2), (3, 3)",
        ],
    );

    // Act
    run(
        &fixture,
        &[
            "CREATE INDEX indexed_n ON indexed (n) WHERE n > 1.5::int",
            "INSERT INTO indexed VALUES (4, 4)",
            "CREATE UNIQUE INDEX indexed_unique ON indexed (n) WHERE n > 2.5::int",
            "INSERT INTO indexed VALUES (6, 3)",
        ],
    );
    let found = lines(
        &fixture,
        "SELECT id FROM indexed WHERE n > 1.5::int ORDER BY id",
    );
    let duplicate = fixture.error("INSERT INTO indexed VALUES (5, 4)");

    // Assert
    assert_eq!(found, ["3", "4", "6"]);
    assert_eq!(duplicate.sql_state(), "23505");
}

#[test]
fn should_refuse_text_with_a_fraction_as_an_integer() {
    // Arrange
    let fixture = empty("fraction-casts-text");

    // Act
    let error = fixture.error("SELECT CAST('2.5' AS INT)");

    // Assert
    assert_eq!(error.sql_state(), "22P02");
}
