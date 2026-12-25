//! The text of an array of dates or times is that of `PostgreSQL`, also when the
//! array declares a precision or has more than one dimension (#2291,
//! `PostgreSQL` 18.6).

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn precise(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "SET TIME ZONE 'Europe/Berlin'",
            "CREATE TABLE z (id INT, b TIMESTAMP(3)[], tz TIMESTAMPTZ(3)[], t TIME(3)[])",
            "INSERT INTO z VALUES (1, \
             ARRAY[TIMESTAMP '2024-01-01 10:00:00.1234'], \
             ARRAY[TIMESTAMPTZ '2024-01-01 10:00:00.1234+00'], \
             ARRAY[TIME '10:00:00.1234'])",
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

const TIMESTAMPS: &str = r#"{"2024-01-01 10:00:00.123"}"#;
const TIMES: &str = "{10:00:00.123}";

#[test]
fn should_cast_an_array_with_a_precision_to_the_postgresql_text() {
    // Arrange
    let fixture = precise("issue-2291-casts");

    // Act
    let casts = texts(
        &fixture,
        "SELECT CAST(b AS TEXT), CAST(t AS TEXT), CAST(b AS VARCHAR(100)), \
         CAST(b::text[] AS TEXT), CAST(t::text[] AS TEXT), CAST(b[1:1] AS TEXT) FROM z",
    );
    let constants = texts(
        &fixture,
        "SELECT CAST(ARRAY[TIMESTAMP '2024-01-01 10:00:00.1234']::timestamp(3)[] AS TEXT), \
         CAST(ARRAY[TIME '10:00:00.1234']::time(2)[] AS TEXT)",
    );

    // Assert
    assert_eq!(
        casts,
        [TIMESTAMPS, TIMES, TIMESTAMPS, TIMESTAMPS, TIMES, TIMESTAMPS]
    );
    assert_eq!(constants, [TIMESTAMPS, "{10:00:00.12}"]);
}

#[test]
fn should_cast_a_nested_timestamp_array_to_the_postgresql_text() {
    // Arrange
    let fixture = precise("issue-2291-nested");

    // Act
    let nested = texts(
        &fixture,
        "SELECT CAST(ARRAY[ARRAY[TIMESTAMP '2024-01-01 10:00:00']] AS TEXT), \
         CAST(ARRAY[ARRAY[TIMESTAMP '2024-01-01 10:00:00']]::timestamp(0)[] AS TEXT)",
    );

    // Assert
    assert_eq!(nested, [r#"{{"2024-01-01 10:00:00"}}"#; 2]);
}

#[test]
fn should_write_an_array_with_a_precision_as_postgresql_does_in_text_functions() {
    // Arrange
    let fixture = precise("issue-2291-functions");

    // Act
    let written = texts(
        &fixture,
        "SELECT concat(b), concat(t), concat_ws('-', b, t), format('%s', b) FROM z",
    );
    let joined = texts(
        &fixture,
        "SELECT array_to_string(b, ','), array_to_string(t, ','), \
         array_to_string(ARRAY[TIMESTAMP '2024-01-01 10:00:00'], ',') FROM z",
    );
    let returned = texts(
        &fixture,
        "UPDATE z SET id = 1 RETURNING CAST(b AS TEXT), concat(t)",
    );

    // Assert
    let both = format!("{TIMESTAMPS}-{TIMES}");
    assert_eq!(written, [TIMESTAMPS, TIMES, both.as_str(), TIMESTAMPS]);
    assert_eq!(
        joined,
        [
            "2024-01-01 10:00:00.123",
            "10:00:00.123",
            "2024-01-01 10:00:00"
        ]
    );
    assert_eq!(returned, [TIMESTAMPS, TIMES]);
}

#[test]
fn should_store_the_postgresql_text_of_a_timestamp_array_in_a_text_array() {
    // Arrange
    let fixture = precise("issue-2291-stored");
    for sql in [
        "CREATE TABLE written (a TEXT[], s TEXT)",
        "INSERT INTO written (a, s) SELECT b, b FROM z",
    ] {
        assert!(fixture.execute(sql).is_ok(), "{sql}");
    }

    // Act
    let stored = texts(&fixture, "SELECT CAST(a AS TEXT), s FROM written");

    // Assert
    assert_eq!(stored, [TIMESTAMPS, TIMESTAMPS]);
}

#[test]
fn should_keep_the_text_of_a_timestamptz_array_with_a_precision() {
    // Arrange
    let fixture = precise("issue-2291-control");

    // Act
    let zoned = texts(&fixture, "SELECT CAST(tz AS TEXT) FROM z");

    // Assert
    assert_eq!(zoned, [r#"{"2024-01-01 11:00:00.123+01"}"#]);
}
