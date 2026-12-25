//! `ORDER BY` of a set operation reads its output columns, whatever columns the
//! tables of its queries have. Expected rows and states are those of
//! `PostgreSQL` 18.6.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 4] = [
    "CREATE TABLE s1 (k INT, v INT)",
    "CREATE TABLE s2 (k INT, w INT)",
    "INSERT INTO s1 VALUES (2, 1), (1, 2)",
    "INSERT INTO s2 VALUES (1, 3), (2, 4)",
];

/// The join whose tables both have the column `k`.
const JOINED: &str = "FROM s1 JOIN s2 ON s1.k = s2.k";

fn fixture() -> SqlFixture {
    sql_fixture("set-order-names", &SETUP)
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

/// Runs each case, in which `{j}` stands for [`JOINED`].
fn answers<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    let fixture = fixture();
    cases
        .iter()
        .map(|(sql, _)| (*sql, answer(&fixture, &sql.replace("{j}", JOINED))))
        .collect()
}

fn expected<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    cases
        .iter()
        .map(|(sql, rows)| (*sql, (*rows).to_owned()))
        .collect()
}

#[test]
fn should_sort_a_set_operation_by_a_name_that_joined_tables_share() {
    // Arrange
    let cases = [
        ("SELECT s1.k {j} UNION SELECT 9 ORDER BY k", "1 2 9"),
        ("SELECT s1.k {j} UNION SELECT 9 ORDER BY k DESC", "9 2 1"),
        ("SELECT s1.k {j} INTERSECT SELECT 1 ORDER BY k", "1"),
        ("SELECT s1.k {j} EXCEPT SELECT 1 ORDER BY k", "2"),
        (
            "SELECT s1.k FROM s1, s2 WHERE s1.k = s2.k UNION ALL SELECT 0 ORDER BY k",
            "0 1 2",
        ),
        (
            "SELECT s2.k AS v, s1.k AS k {j} UNION SELECT 9, 9 ORDER BY v, k",
            "1|1 2|2 9|9",
        ),
        (
            "SELECT s1.k, s1.v {j} UNION SELECT 9, 9 ORDER BY k",
            "1|2 2|1 9|9",
        ),
        (
            "SELECT s1.k + 0 AS k {j} UNION SELECT 9 ORDER BY k",
            "1 2 9",
        ),
        ("SELECT max(s1.k) {j} UNION SELECT 9 ORDER BY max", "2 9"),
        (
            "SELECT q.k FROM (SELECT s1.k {j} UNION SELECT 9 ORDER BY k) q",
            "1 2 9",
        ),
        (
            "WITH c AS (SELECT s1.k {j} UNION SELECT 9 ORDER BY k DESC) SELECT * FROM c",
            "9 2 1",
        ),
        (
            "SELECT s1.k {j} UNION (SELECT s2.k {j} UNION SELECT 8) ORDER BY k",
            "1 2 8",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_refuse_a_set_operation_order_name_that_its_outputs_do_not_give_once() {
    // Arrange
    let cases = [
        ("SELECT k, k FROM s1 UNION SELECT 9, 9 ORDER BY k", "42702"),
        (
            "SELECT v AS k, k FROM s1 UNION SELECT 9, 9 ORDER BY k",
            "42702",
        ),
        ("SELECT s1.k AS z {j} UNION SELECT 9 ORDER BY k", "42703"),
        ("SELECT s1.v {j} UNION SELECT 9 ORDER BY k", "42703"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_keep_the_order_of_a_set_operation_that_already_worked() {
    // Arrange
    let cases = [
        ("SELECT s1.k {j} UNION SELECT 9 ORDER BY 1", "1 2 9"),
        (
            "SELECT s1.k, s2.k {j} UNION SELECT 9, 9 ORDER BY k",
            "42702",
        ),
        ("SELECT s1.k {j} UNION SELECT 9 ORDER BY nope", "42703"),
        ("SELECT k FROM s1 UNION SELECT k FROM s2 ORDER BY k", "1 2"),
        (
            "SELECT k AS \"K\" FROM s1 UNION SELECT 7 ORDER BY \"K\"",
            "1 2 7",
        ),
        ("SELECT s1.k {j} ORDER BY k", "1 2"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}
