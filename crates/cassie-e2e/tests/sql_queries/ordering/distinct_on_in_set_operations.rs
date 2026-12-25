//! `DISTINCT ON` in the first query of a set operation: the `ORDER BY` of the
//! operation orders its result, so it need not start with the keys. Expected
//! rows and states are those of `PostgreSQL` 18.6.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 2] = [
    "CREATE TABLE dt (id INT PRIMARY KEY, v INT, w INT)",
    "INSERT INTO dt VALUES (1, 5, 50), (2, 5, 50), (3, 6, 60)",
];

fn fixture() -> SqlFixture {
    sql_fixture("distinct-on-in-set-operations", &SETUP)
}

/// The rows of `sql`, or its SQLSTATE.
fn answer(fixture: &SqlFixture, sql: &str) -> String {
    let cell = |value: &Value| match value {
        Value::Int64(value) => value.to_string(),
        other => format!("{other:?}"),
    };
    match fixture.execute(sql) {
        Ok(result) => result
            .rows()
            .iter()
            .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("|"))
            .collect::<Vec<_>>()
            .join(" "),
        Err(error) => error.descriptor().sql_state.to_string(),
    }
}

fn answers<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    let fixture = fixture();
    cases
        .iter()
        .map(|(sql, _)| (*sql, answer(&fixture, sql)))
        .collect()
}

fn expected<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    cases
        .iter()
        .map(|(sql, rows)| (*sql, (*rows).to_owned()))
        .collect()
}

#[test]
fn should_accept_distinct_on_in_the_first_query_of_a_set_operation() {
    // Arrange
    let cases = [
        (
            "SELECT DISTINCT ON (v) w FROM dt UNION ALL SELECT 9 ORDER BY 1",
            "9 50 60",
        ),
        (
            "SELECT DISTINCT ON (v) w, v FROM dt UNION SELECT 9, 9 ORDER BY w DESC",
            "60|6 50|5 9|9",
        ),
        (
            "SELECT DISTINCT ON (v) w FROM dt EXCEPT SELECT 50 ORDER BY w",
            "60",
        ),
        (
            "SELECT DISTINCT ON (v) w FROM dt INTERSECT SELECT 50 ORDER BY 1",
            "50",
        ),
        (
            "SELECT x.w FROM (SELECT DISTINCT ON (v) w FROM dt UNION SELECT 9) x ORDER BY x.w",
            "9 50 60",
        ),
        (
            "SELECT count(*) FROM (SELECT DISTINCT ON (v) id FROM dt UNION ALL SELECT 9) s",
            "3",
        ),
        (
            "SELECT DISTINCT ON (v) v FROM dt UNION ALL SELECT DISTINCT ON (w) w FROM dt ORDER BY 1",
            "5 6 50 60",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_refuse_another_leading_order_than_the_distinct_keys_with_42p10() {
    // Arrange
    let cases = [
        ("SELECT DISTINCT ON (v) id FROM dt ORDER BY id", "42P10"),
        ("SELECT DISTINCT ON (v) id FROM dt ORDER BY w", "42P10"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_keep_distinct_on_without_order_by() {
    // Arrange
    let cases = [
        ("SELECT DISTINCT ON (v) v FROM dt", "5 6"),
        ("SELECT DISTINCT ON (v, w) w, v FROM dt", "50|5 60|6"),
        ("SELECT DISTINCT ON (v) w FROM dt LIMIT 1", "50"),
        (
            "SELECT count(*) FROM (SELECT DISTINCT ON (v) id FROM dt) x",
            "2",
        ),
        ("SELECT (SELECT DISTINCT ON (v) w FROM dt LIMIT 1)", "50"),
        (
            "SELECT DISTINCT ON (v) v FROM dt UNION SELECT 9 ORDER BY v",
            "5 6 9",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}
