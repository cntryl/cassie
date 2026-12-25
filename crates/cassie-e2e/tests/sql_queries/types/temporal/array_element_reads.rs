//! A date or time read out of an array, by a subscript or by `unnest`, is a value
//! of its type: it is converted in the session time zone, as a column is (#2189).
//! The expected texts are those of `PostgreSQL` 18.6.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn berlin(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "SET TIME ZONE 'Europe/Berlin'",
            "CREATE TABLE elements (id INT PRIMARY KEY, a TIMESTAMP[], d DATE[], c TIME[])",
            "INSERT INTO elements VALUES \
             (1, '{2026-01-01 12:00:00,2026-07-01 12:00:00}', '{2026-01-01}', '{10:00:00}')",
        ],
    )
}

/// The cells of the rows of `sql`, row after row.
fn texts(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    fixture
        .rows(sql)
        .into_iter()
        .flatten()
        .map(|value| match value {
            Value::String(text) => text,
            other => format!("{other:?}"),
        })
        .collect()
}

const WINTER: &str = "2026-01-01 12:00:00+01";
const SUMMER: &str = "2026-07-01 12:00:00+02";

#[test]
fn should_read_a_subscript_of_an_array_constructor_as_a_value_of_its_type() {
    // Arrange
    let fixture = berlin("issue-2189-constructor");

    // Act
    let read = texts(
        &fixture,
        "SELECT CAST((ARRAY[TIMESTAMP '2026-01-01 12:00:00'])[1]::timestamptz AS TEXT), \
         CAST((ARRAY[TIMESTAMP '2026-07-01 12:00:00'])[1]::timestamptz AS TEXT), \
         CAST((ARRAY[TIMESTAMP '2026-01-01 12:00:00'])[1]::time AS TEXT), \
         CAST((ARRAY[DATE '2026-01-05'])[1] + 1 AS TEXT), \
         CAST((ARRAY[ARRAY[TIMESTAMP '2026-07-01 12:00:00']])[1][1]::timestamptz AS TEXT)",
    );

    // Assert
    assert_eq!(read, [WINTER, SUMMER, "12:00:00", "2026-01-06", SUMMER]);
}

#[test]
fn should_read_a_subscript_of_an_array_column_as_a_value_of_its_type() {
    // Arrange
    let fixture = berlin("issue-2189-column");

    // Act
    let columns = texts(
        &fixture,
        "SELECT CAST(a[1]::timestamptz AS TEXT), CAST(a[2]::timestamptz AS TEXT), \
         CAST(a[2]::time AS TEXT), CAST(d[1]::timestamptz AS TEXT), \
         CAST(c[1] + INTERVAL '1 hour' AS TEXT) FROM elements",
    );
    let derived = texts(
        &fixture,
        "SELECT CAST(x::timestamptz AS TEXT) FROM (SELECT a[1] AS x FROM elements) s",
    );
    let with_query = texts(
        &fixture,
        "WITH w AS (SELECT a FROM elements) SELECT CAST(a[2]::timestamptz AS TEXT) FROM w",
    );
    let found =
        fixture.rows("SELECT id FROM elements WHERE a[1] = TIMESTAMPTZ '2026-01-01 11:00:00+00'");

    // Assert
    assert_eq!(
        columns,
        [
            WINTER,
            SUMMER,
            "12:00:00",
            "2026-01-01 00:00:00+01",
            "11:00:00"
        ]
    );
    assert_eq!(derived, [WINTER]);
    assert_eq!(with_query, [SUMMER]);
    assert_eq!(found, vec![vec![Value::Int64(1)]]);
}

#[test]
fn should_write_a_subscript_to_a_timestamptz_column_in_the_session_zone() {
    // Arrange
    let fixture = berlin("issue-2189-write");
    let writes = [
        "CREATE TABLE copies (id INT PRIMARY KEY, t TIMESTAMPTZ)",
        "INSERT INTO copies (id, t) VALUES (1, (ARRAY[TIMESTAMP '2026-07-01 12:00:00'])[1])",
        "INSERT INTO copies (id, t) SELECT 2, a[1] FROM elements",
        "INSERT INTO copies (id) VALUES (3)",
        "UPDATE copies SET t = (SELECT a[2] FROM elements) WHERE id = 3",
    ];

    // Act
    for sql in writes {
        assert!(fixture.execute(sql).is_ok(), "{sql}");
    }
    let stored = texts(&fixture, "SELECT CAST(t AS TEXT) FROM copies ORDER BY id");

    // Assert
    assert_eq!(stored, [SUMMER, WINTER, SUMMER]);
}

#[test]
fn should_give_the_elements_of_unnest_as_values_of_their_type() {
    // Arrange
    let fixture = berlin("issue-2189-unnest");

    // Act
    let constant = texts(
        &fixture,
        "SELECT CAST(u::timestamptz AS TEXT), CAST(u::time AS TEXT) \
         FROM unnest(ARRAY[TIMESTAMP '2026-07-01 12:00:00']) AS t(u)",
    );
    let lateral = texts(
        &fixture,
        "SELECT CAST(x.u::timestamptz AS TEXT) \
         FROM elements, unnest(elements.a) AS x(u) ORDER BY x.u",
    );
    let calculated = texts(
        &fixture,
        "SELECT CAST(u + INTERVAL '1 day' AS TEXT) \
         FROM unnest(ARRAY[DATE '2026-07-01']) AS t(u)",
    );

    // Assert
    assert_eq!(constant, [SUMMER, "12:00:00"]);
    assert_eq!(lateral, [WINTER, SUMMER]);
    assert_eq!(calculated, ["2026-07-02 00:00:00"]);
}

#[test]
fn should_name_a_cast_subscript_after_its_array() {
    // Arrange
    let fixture = berlin("issue-2189-names");

    // Act
    let result = fixture
        .execute("SELECT a[1], a[1]::timestamptz, (a[1:2])[2] FROM elements")
        .expect("subscripts");
    let derived = texts(
        &fixture,
        "SELECT CAST(\"array\" AS TEXT) FROM (SELECT (ARRAY[DATE '2026-01-05'])[1]) s",
    );

    // Assert
    let names: Vec<&str> = result
        .columns()
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(names, ["a", "a", "a"]);
    assert_eq!(derived, ["2026-01-05"]);
}

#[test]
fn should_convert_an_array_cast_to_timestamptz_in_the_session_zone() {
    // Arrange
    let fixture = berlin("issue-2189-array-cast");

    // Act
    let cast = texts(
        &fixture,
        "SELECT CAST(a::timestamptz[] AS TEXT) FROM elements",
    );

    // Assert
    assert_eq!(
        cast,
        [r#"{"2026-01-01 12:00:00+01","2026-07-01 12:00:00+02"}"#]
    );
}
