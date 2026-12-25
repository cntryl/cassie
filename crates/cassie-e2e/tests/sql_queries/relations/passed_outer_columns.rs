//! A derived table or `WITH` query of a subquery passes a column of the outer
//! query on with its type. Expected answers are those of `PostgreSQL` 18.6.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE s (k INT, w INT)",
            "CREATE TABLE n (k INT)",
            "CREATE TABLE m (k TEXT)",
            "INSERT INTO s VALUES (7, 70)",
            "INSERT INTO n VALUES (1), (2)",
            "INSERT INTO m VALUES ('x')",
        ],
    )
}

/// The rows as text, or the error.
fn answer(fixture: &SqlFixture, sql: &str) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "-".to_owned(),
        Value::Int64(value) => value.to_string(),
        Value::String(value) => value.clone(),
        other => format!("{other:?}"),
    };
    match fixture.execute(sql) {
        Ok(result) => result
            .rows()
            .iter()
            .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("|"))
            .collect::<Vec<_>>()
            .join(" "),
        Err(error) => error.to_string(),
    }
}

#[test]
fn should_compute_with_an_outer_column_that_a_derived_table_passes_on() {
    // Arrange
    let fixture = fixture("passed-outer-columns");
    let cases = [
        (
            "SELECT s.k, (SELECT q.a + 1 FROM (SELECT s.k AS a) q) FROM s",
            "7|8",
        ),
        (
            "SELECT (SELECT sum(q.a) FROM (SELECT s.k AS a UNION ALL SELECT 1) q) FROM s",
            "8",
        ),
        (
            "SELECT (SELECT q.a + 1 FROM (SELECT CASE WHEN true THEN s.k END AS a) q) FROM s",
            "8",
        ),
        (
            "SELECT (SELECT q.a + 1 FROM (SELECT o.k AS a) q) FROM s AS o",
            "8",
        ),
        (
            "SELECT (WITH q AS (SELECT s.k AS a) SELECT a + 1 FROM q) FROM s",
            "8",
        ),
        (
            "SELECT x.b FROM s CROSS JOIN LATERAL (SELECT q.a + 1 AS b FROM (SELECT s.k AS a) q) x",
            "8",
        ),
        ("SELECT q.a + 1 FROM s, LATERAL (SELECT s.k AS a) q", "8"),
        ("SELECT (SELECT -q.a FROM (SELECT s.k) q(a)) FROM s", "-7"),
        (
            "SELECT s.k FROM s WHERE (SELECT q.a * 2 FROM (SELECT s.w AS a) q) = 140",
            "7",
        ),
        (
            "UPDATE s SET w = (SELECT q.a + 1 FROM (SELECT s.k AS a) q) RETURNING w",
            "8",
        ),
    ];

    // Act
    let answers = cases.map(|(sql, _)| answer(&fixture, sql));

    // Assert
    assert_eq!(answers, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_aggregate_an_outer_column_that_a_derived_table_passes_on() {
    // Arrange
    let fixture = fixture("aggregated-outer-columns");
    let cases = [
        (
            "SELECT (SELECT sum(q.a) FROM (SELECT s.k AS a) q) FROM s",
            "7",
        ),
        (
            "SELECT (SELECT avg(q.a)::text FROM (SELECT s.k AS a) q) FROM s",
            "7.0000000000000000",
        ),
        (
            "SELECT (SELECT round(q.a)::text FROM (SELECT s.k AS a) q) FROM s",
            "7",
        ),
        (
            "SELECT (WITH q AS (SELECT s.k AS a) SELECT sum(a) FROM q) FROM s",
            "7",
        ),
        (
            "SELECT x.b FROM s CROSS JOIN LATERAL \
             (SELECT sum(q.a) AS b FROM (SELECT s.k AS a) q) x",
            "7",
        ),
        (
            "SELECT s.k FROM s WHERE (SELECT sum(q.a) FROM (SELECT s.w AS a) q) = 70",
            "7",
        ),
        (
            "SELECT (SELECT sum(q.k) FROM (SELECT o.k) q GROUP BY q.k) FROM s AS o",
            "7",
        ),
    ];

    // Act
    let answers = cases.map(|(sql, _)| answer(&fixture, sql));

    // Assert
    assert_eq!(answers, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_keep_the_column_of_a_subquery_s_own_table_in_a_derived_table() {
    // Arrange
    let fixture = fixture("own-columns-beside-outer-ones");
    let cases = [
        ("SELECT (SELECT q.a FROM (SELECT s.k AS a) q) FROM s", "7"),
        (
            "SELECT (SELECT q.a + 1 FROM (SELECT s.k::int AS a) q) FROM s",
            "8",
        ),
        (
            "SELECT (SELECT q.a + 1 FROM (SELECT k AS a FROM n ORDER BY k LIMIT 1) q) FROM s",
            "2",
        ),
        (
            "SELECT (SELECT q.a || '!' FROM (SELECT k AS a FROM m) q) FROM s",
            "x!",
        ),
        (
            "SELECT (SELECT q.a || '!' FROM (SELECT (SELECT k FROM m) AS a) q) FROM s",
            "x!",
        ),
        (
            "SELECT (SELECT q.a || '!' FROM (SELECT (SELECT k) AS a FROM m) q) FROM s",
            "x!",
        ),
    ];

    // Act
    let answers = cases.map(|(sql, _)| answer(&fixture, sql));

    // Assert
    assert_eq!(answers, cases.map(|(_, expected)| expected.to_owned()));
}
