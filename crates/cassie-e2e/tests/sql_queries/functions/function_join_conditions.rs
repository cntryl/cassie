//! A function that reads a table works in the `ON` condition of a join as it
//! does in `WHERE`. The expected rows are those of `PostgreSQL` 18.6.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 7] = [
    "CREATE TABLE p (id INT PRIMARY KEY)",
    "CREATE TABLE q (pid INT, w INT)",
    "CREATE TABLE e (n INT)",
    "INSERT INTO p VALUES (1), (2), (3)",
    "INSERT INTO q VALUES (1, 6), (2, 7), (9, 5)",
    "INSERT INTO e VALUES (1)",
    "CREATE FUNCTION tot(a INT) RETURNS INT STABLE \
     AS '(SELECT max(w) FROM q WHERE pid = a)'",
];

fn fixture() -> SqlFixture {
    sql_fixture("function-join-conditions", &SETUP)
}

/// The rows of `sql`, or its SQLSTATE.
fn answer(fixture: &SqlFixture, sql: &str) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "-".to_owned(),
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
fn should_read_a_table_reading_function_in_each_kind_of_join_condition() {
    // Arrange
    let cases = [
        (
            "SELECT p.id, q.w FROM p JOIN q ON q.w = tot(p.id) ORDER BY p.id, q.w",
            "1|6 2|7",
        ),
        (
            "SELECT p.id, q.w FROM p LEFT JOIN q ON q.w = tot(p.id) ORDER BY p.id, q.w",
            "1|6 2|7 3|-",
        ),
        (
            "SELECT p.id, q.w FROM p RIGHT JOIN q ON q.w = tot(p.id) ORDER BY p.id, q.w",
            "1|6 2|7 -|5",
        ),
        (
            "SELECT p.id, q.w FROM p FULL JOIN q ON q.w = tot(p.id) ORDER BY p.id, q.w",
            "1|6 2|7 3|- -|5",
        ),
        (
            "SELECT p.id, q.w FROM p JOIN q ON q.pid = p.id AND q.w = tot(p.id) ORDER BY p.id",
            "1|6 2|7",
        ),
        (
            "SELECT p.id, q.w FROM p LEFT JOIN q ON q.pid = p.id AND tot(p.id) > 6 ORDER BY p.id",
            "1|- 2|7 3|-",
        ),
        (
            "SELECT p.id, q.w FROM p JOIN q ON q.w > tot(1) ORDER BY p.id, q.w",
            "1|7 2|7 3|7",
        ),
        (
            "SELECT p.id, x.w FROM p LEFT JOIN LATERAL (SELECT w FROM q WHERE q.pid = p.id) x \
             ON x.w = tot(p.id) ORDER BY p.id",
            "1|6 2|7 3|-",
        ),
        (
            "SELECT p.id, q.w, e.n FROM p JOIN q ON q.w = tot(p.id) \
             JOIN e ON e.n <= tot(p.id) ORDER BY p.id",
            "1|6|1 2|7|1",
        ),
        (
            "SELECT (SELECT count(*) FROM q JOIN e ON q.w = tot(p.id)) FROM p ORDER BY p.id",
            "1 1 0",
        ),
        (
            "CREATE VIEW jv AS SELECT p.id, q.w FROM p JOIN q ON q.w = tot(p.id)",
            "",
        ),
        ("SELECT * FROM jv ORDER BY id", "1|6 2|7"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_keep_a_table_reading_function_in_where_of_a_join() {
    // Arrange
    let cases = [
        (
            "SELECT p.id, q.w FROM p, q WHERE q.w = tot(p.id) ORDER BY p.id",
            "1|6 2|7",
        ),
        (
            "SELECT p.id, q.w FROM p JOIN q ON EXISTS (SELECT 1 FROM e WHERE e.n = q.w - 5) \
             AND q.w = tot(p.id) ORDER BY p.id",
            "1|6",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}
