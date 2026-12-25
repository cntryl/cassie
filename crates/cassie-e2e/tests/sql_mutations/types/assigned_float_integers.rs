//! A `double precision` or `real` value that is assigned to an integer column is
//! rounded half to even, and `numeric` half away from zero (#2340,
//! `PostgreSQL` 18.6).

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn readings(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE readings \
             (id INT PRIMARY KEY, n INT, s SMALLINT, b BIGINT, f FLOAT, r REAL)",
            "INSERT INTO readings VALUES \
             (1, 0, 0, 0, 2.5, 3.5), (2, 0, 0, 0, -2.5, -1.5), (3, 0, 0, 0, 3.5, 2.5)",
            "CREATE TABLE incoming (id INT PRIMARY KEY, f FLOAT)",
            "INSERT INTO incoming VALUES (5, 6.5), (7, 8.5)",
        ],
    )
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
            Ok(_) => format!("{sql}: stored"),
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
fn should_round_a_float_column_half_to_even_in_an_update() {
    // Arrange
    let fixture = readings("float-integers-update");

    // Act
    run(&fixture, &["UPDATE readings SET n = f, s = r, b = f"]);
    let stored = lines(&fixture, "SELECT n, s, b FROM readings ORDER BY id");

    // Assert
    assert_eq!(stored, ["2 4 2", "-2 -2 -2", "4 2 4"]);
}

#[test]
fn should_round_a_float_value_in_every_kind_of_write() {
    // Arrange
    let fixture = readings("float-integers-writes");

    // Act
    run(
        &fixture,
        &[
            "INSERT INTO readings (id, n) SELECT 4, avg(f) FROM incoming",
            "INSERT INTO readings (id, n) VALUES (5, 2.5::float8)",
            "INSERT INTO readings (id, n) VALUES (6, 4.5::real)",
            "INSERT INTO readings (id, n) VALUES (1, 1) \
             ON CONFLICT (id) DO UPDATE SET n = readings.f + 2",
            "MERGE INTO readings USING incoming ON readings.id = incoming.id \
             WHEN MATCHED THEN UPDATE SET s = incoming.f \
             WHEN NOT MATCHED THEN INSERT (id, n) VALUES (incoming.id, incoming.f)",
            "UPDATE readings SET b = incoming.f FROM incoming WHERE readings.id = incoming.id",
            "UPDATE readings SET n = (SELECT avg(f) FROM incoming) WHERE id = 2",
        ],
    );
    let stored = lines(&fixture, "SELECT id, n, s, b FROM readings ORDER BY id");

    // Assert
    assert_eq!(
        stored,
        [
            "1 4 0 0",
            "2 8 0 0",
            "3 0 0 0",
            "4 8 NULL NULL",
            "5 2 6 6",
            "6 4 NULL NULL",
            "7 8 NULL 8",
        ]
    );
}

#[test]
fn should_round_a_float_parameter_half_to_even() {
    // Arrange
    let fixture = readings("float-integers-parameter");

    // Act
    let stored = fixture.cassie.execute_sql(
        &fixture.session,
        "UPDATE readings SET n = $1, b = $2 WHERE id = 1 RETURNING n, b",
        vec![Value::Float64(2.5), Value::Float64(-3.5)],
    );

    // Assert
    assert_eq!(
        stored.map(|result| result.rows().to_vec()).ok(),
        Some(vec![vec![Value::Int64(2), Value::Int64(-4)]])
    );
}

#[test]
fn should_report_a_float_that_no_integer_column_can_hold() {
    // Arrange
    let fixture = readings("float-integers-range");
    let statements = [
        "UPDATE readings SET n = CAST('NaN' AS FLOAT) WHERE id = 1",
        "UPDATE readings SET n = CAST('Infinity' AS FLOAT) WHERE id = 1",
        "UPDATE readings SET b = CAST('-Infinity' AS REAL) WHERE id = 1",
        "UPDATE readings SET n = 3000000000.5::float8 WHERE id = 1",
        "UPDATE readings SET s = 32767.5::float8 WHERE id = 1",
        "INSERT INTO readings (id, s) SELECT 8, f * 20000 FROM readings WHERE id = 3",
    ];

    // Act
    let refused = states(&fixture, &statements);
    run(
        &fixture,
        &["UPDATE readings SET s = 32767.4::float8, n = -2147483648.5::float8 WHERE id = 1"],
    );
    let limits = lines(&fixture, "SELECT s, n FROM readings WHERE id = 1");

    // Assert
    assert_eq!(refused, expected_states(&statements, "22003"));
    assert_eq!(limits, ["32767 -2147483648"]);
}

#[test]
fn should_round_a_float_value_into_a_domain_column() {
    // Arrange
    let fixture = sql_fixture(
        "float-integers-domain",
        &[
            "CREATE DOMAIN small_count AS INT CHECK (VALUE < 10)",
            "CREATE TABLE counts (id INT PRIMARY KEY, n small_count)",
            "INSERT INTO counts VALUES (1, 0)",
        ],
    );

    // Act
    run(&fixture, &["UPDATE counts SET n = 2.5::float8"]);
    let stored = lines(&fixture, "SELECT n FROM counts");
    let violated = fixture.error("UPDATE counts SET n = 20.5::float8");

    // Assert
    assert_eq!(stored, ["2"]);
    assert_eq!(violated.sql_state(), "23514");
}

#[test]
fn should_round_the_float_elements_of_an_integer_array() {
    // Arrange
    let fixture = readings("float-integers-arrays");
    run(
        &fixture,
        &["CREATE TABLE series (id INT PRIMARY KEY, a INT[], s SMALLINT[])"],
    );
    let read = "SELECT CAST(a AS TEXT), CAST(s AS TEXT) FROM series ORDER BY id";

    // Act
    run(
        &fixture,
        &["INSERT INTO series SELECT 1, ARRAY[f, f + 1], ARRAY[f] FROM incoming WHERE id = 5"],
    );
    let inserted = lines(&fixture, read);
    run(
        &fixture,
        &[
            "UPDATE series SET a[1] = incoming.f, s[2] = incoming.f - 4 \
           FROM incoming WHERE incoming.id = 7",
        ],
    );
    let assigned = lines(&fixture, read);
    run(
        &fixture,
        &["INSERT INTO series (id, a) VALUES (2, ARRAY[2.5::float8, -2.5])"],
    );
    let mixed = lines(&fixture, read);

    // Assert
    assert_eq!(inserted, ["{6,8} {6}"]);
    assert_eq!(assigned, ["{8,8} {6,4}"]);
    assert_eq!(mixed, ["{8,8} {6,4}", "{2,-2} NULL"]);
}

#[test]
fn should_keep_rounding_a_numeric_value_away_from_zero() {
    // Arrange
    let fixture = readings("float-integers-numeric");

    // Act
    run(
        &fixture,
        &["UPDATE readings SET n = 2.5, s = -2.5::numeric, b = 2.5 + 0 WHERE id = 1"],
    );
    let stored = lines(&fixture, "SELECT n, s, b FROM readings WHERE id = 1");
    let text = fixture.error("UPDATE readings SET n = '2.5' WHERE id = 1");

    // Assert
    assert_eq!(stored, ["3 -3 3"]);
    assert_eq!(text.sql_state(), "22P02");
}
