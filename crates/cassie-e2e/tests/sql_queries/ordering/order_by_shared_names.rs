//! A bare name in `ORDER BY` names an output column before it names a column
//! of the source, also where several relations of a join have that name.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn shared_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE p (id INT PRIMARY KEY, a INT, c INT)",
            "INSERT INTO p VALUES (1, 10, 5), (2, 40, 7), (3, 30, 6)",
            "CREATE TABLE q (k INT, a INT)",
            "INSERT INTO q VALUES (1, 3), (2, 2), (3, 1)",
        ],
    )
}

fn numbers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

#[test]
fn should_sort_a_join_by_an_output_name_that_both_tables_have() {
    // Arrange
    let fixture = shared_fixture("shared_names_sorted");
    let ascending = numbers(&[&[10], &[30], &[40]]);
    let cases = [
        (
            "SELECT p.a FROM p JOIN q ON p.id = q.k ORDER BY a",
            ascending.clone(),
        ),
        (
            "SELECT p.a FROM p JOIN q ON p.id = q.k ORDER BY a LIMIT 1",
            numbers(&[&[10]]),
        ),
        (
            "SELECT p.c AS a FROM p JOIN q ON p.id = q.k ORDER BY a",
            numbers(&[&[5], &[6], &[7]]),
        ),
        (
            "SELECT p.c AS a FROM p JOIN q ON p.id = q.k ORDER BY 1 LIMIT 1",
            numbers(&[&[5]]),
        ),
        (
            "SELECT p.c AS a, q.a AS b FROM p JOIN q ON p.id = q.k ORDER BY a, b",
            numbers(&[&[5, 3], &[6, 1], &[7, 2]]),
        ),
        (
            "SELECT p.c + 0 AS a FROM p JOIN q ON p.id = q.k ORDER BY a",
            numbers(&[&[5], &[6], &[7]]),
        ),
        (
            "SELECT abs(p.c) AS a FROM p JOIN q ON p.id = q.k ORDER BY a DESC LIMIT 2",
            numbers(&[&[7], &[6]]),
        ),
        (
            "SELECT DISTINCT p.a FROM p JOIN q ON p.id = q.k ORDER BY a DESC",
            numbers(&[&[40], &[30], &[10]]),
        ),
        (
            "SELECT DISTINCT ON (a) p.a, p.c FROM p JOIN q ON p.id = q.k ORDER BY a, c",
            numbers(&[&[10, 5], &[30, 6], &[40, 7]]),
        ),
        (
            "SELECT p.a, p.a FROM p JOIN q ON p.id = q.k ORDER BY a",
            numbers(&[&[10, 10], &[30, 30], &[40, 40]]),
        ),
        (
            "SELECT p.* FROM p JOIN q ON p.id = q.k ORDER BY a",
            numbers(&[&[1, 10, 5], &[3, 30, 6], &[2, 40, 7]]),
        ),
        (
            "SELECT p.a FROM p, q WHERE p.id = q.k ORDER BY a DESC",
            numbers(&[&[40], &[30], &[10]]),
        ),
    ];

    // Act
    let results = cases.clone().map(|(sql, _)| fixture.rows(sql));

    // Assert
    for ((sql, expected), rows) in cases.into_iter().zip(results) {
        assert_eq!(rows, expected, "{sql}");
    }
}

#[test]
fn should_sort_a_shared_output_name_in_every_query_shape() {
    // Arrange
    let fixture = shared_fixture("shared_names_shapes");
    let cases = [
        (
            "SELECT (SELECT p.a FROM p JOIN q ON p.id = q.k ORDER BY a LIMIT 1)",
            numbers(&[&[10]]),
        ),
        (
            "SELECT a FROM (SELECT p.a FROM p JOIN q ON p.id = q.k ORDER BY a) s",
            numbers(&[&[10], &[30], &[40]]),
        ),
        (
            "WITH w AS (SELECT p.c AS a FROM p JOIN q ON p.id = q.k ORDER BY a LIMIT 2) \
             SELECT * FROM w",
            numbers(&[&[5], &[6]]),
        ),
        (
            "SELECT x.a FROM p x JOIN p y ON x.id = y.id ORDER BY a DESC",
            numbers(&[&[40], &[30], &[10]]),
        ),
        (
            "SELECT x.c AS a FROM p x JOIN q y ON x.id = y.k ORDER BY a",
            numbers(&[&[5], &[6], &[7]]),
        ),
        (
            "SELECT p.a, count(*) FROM p JOIN q ON p.id = q.k GROUP BY p.a ORDER BY a",
            numbers(&[&[10, 1], &[30, 1], &[40, 1]]),
        ),
        (
            "SELECT q.a, sum(p.c) FROM p JOIN q ON p.id = q.k GROUP BY q.a ORDER BY a",
            numbers(&[&[1, 6], &[2, 7], &[3, 5]]),
        ),
        // The column that the output reads stays apart from another output of its name.
        (
            "SELECT c AS a, id AS c FROM p JOIN q ON p.id = q.k ORDER BY a",
            numbers(&[&[5, 1], &[6, 3], &[7, 2]]),
        ),
    ];

    // Act
    let results = cases.clone().map(|(sql, _)| fixture.rows(sql));

    // Assert
    for ((sql, expected), rows) in cases.into_iter().zip(results) {
        assert_eq!(rows, expected, "{sql}");
    }
}

#[test]
fn should_refuse_a_shared_name_that_no_single_output_has() {
    // Arrange
    let fixture = shared_fixture("shared_names_refused");
    let cases = [
        "SELECT p.a AS x FROM p JOIN q ON p.id = q.k ORDER BY a",
        "SELECT p.a, q.a FROM p JOIN q ON p.id = q.k ORDER BY a",
        "SELECT p.c AS a, q.a FROM p JOIN q ON p.id = q.k ORDER BY a",
        "SELECT * FROM p JOIN q ON p.id = q.k ORDER BY a",
        "SELECT p.a FROM p JOIN q ON p.id = q.k ORDER BY a + 1",
        "SELECT a FROM p JOIN q ON p.id = q.k ORDER BY a",
        "SELECT p.a FROM p JOIN q ON p.id = q.k GROUP BY a, p.a ORDER BY p.a",
    ];

    // Act
    let errors = cases.map(|sql| (sql, fixture.error(sql)));

    // Assert
    for (sql, error) in errors {
        assert_eq!(error.sql_state(), "42702", "{sql}: {error}");
    }
}
