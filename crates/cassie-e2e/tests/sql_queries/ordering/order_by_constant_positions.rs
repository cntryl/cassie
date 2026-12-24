//! An `ORDER BY` position that names a constant output column stands for that
//! constant, which is not read as a position again.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn constant_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE z3 (a INT, b INT)",
            "INSERT INTO z3 VALUES (2, 2), (3, 1)",
            "CREATE TABLE z2 (x INT)",
            "CREATE TABLE z4 (x INT, y INT)",
            "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
            "INSERT INTO src VALUES (1, 30), (2, 10), (3, 20)",
        ],
    )
}

fn numbers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

#[test]
fn should_return_the_constant_that_a_position_names() {
    // Arrange
    let fixture = constant_fixture("constant_position_values");
    let cases = [
        ("SELECT 50 ORDER BY 1", numbers(&[&[50]])),
        ("SELECT -1 ORDER BY 1", numbers(&[&[-1]])),
        ("SELECT (SELECT 50 ORDER BY 1)", numbers(&[&[50]])),
        (
            "SELECT EXISTS(SELECT 50 ORDER BY 1)",
            vec![vec![Value::Bool(true)]],
        ),
        (
            "WITH c AS (SELECT 50 ORDER BY 1) SELECT * FROM c",
            numbers(&[&[50]]),
        ),
        (
            "SELECT a FROM z3 WHERE a IN (SELECT 2 ORDER BY 1)",
            numbers(&[&[2]]),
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
fn should_sort_by_the_other_keys_beside_a_position_of_a_constant() {
    // Arrange
    let fixture = constant_fixture("constant_position_keys");
    let cases = [
        (
            "SELECT 2, b FROM z3 ORDER BY 1, a",
            numbers(&[&[2, 2], &[2, 1]]),
        ),
        (
            "SELECT 2, b FROM z3 ORDER BY 1, a LIMIT 1",
            numbers(&[&[2, 2]]),
        ),
        (
            "SELECT 2, b FROM z3 ORDER BY 1 DESC, b DESC LIMIT 1 OFFSET 1",
            numbers(&[&[2, 1]]),
        ),
        (
            "SELECT 1::int, b FROM z3 ORDER BY 1, b",
            numbers(&[&[1, 1], &[1, 2]]),
        ),
        (
            "SELECT a, 4 FROM z3 ORDER BY 2, 1 DESC",
            numbers(&[&[3, 4], &[2, 4]]),
        ),
        (
            "SELECT DISTINCT 5, b FROM z3 ORDER BY 1, b",
            numbers(&[&[5, 1], &[5, 2]]),
        ),
        (
            "SELECT DISTINCT ON (b) 5, b FROM z3 ORDER BY b, 1",
            numbers(&[&[5, 1], &[5, 2]]),
        ),
        (
            "SELECT 5, count(*) FROM z3 GROUP BY 1 ORDER BY 1",
            numbers(&[&[5, 2]]),
        ),
    ];

    // Act
    let first = cases.clone().map(|(sql, _)| fixture.rows(sql));
    let again = cases.clone().map(|(sql, _)| fixture.rows(sql));

    // Assert
    for (((sql, expected), rows), rerun) in cases.into_iter().zip(first).zip(again) {
        assert_eq!(rows, expected, "{sql}");
        assert_eq!(rerun, expected, "{sql}");
    }
}

#[test]
fn should_sort_by_a_position_of_a_bound_parameter() {
    // Arrange
    let fixture = constant_fixture("constant_position_parameter");

    // Act
    let result = fixture.cassie.execute_sql(
        &fixture.session,
        "SELECT $1::int, b FROM z3 ORDER BY 1, b",
        vec![Value::Int64(7)],
    );

    // Assert
    let rows = result.expect("bound parameter").rows().to_vec();
    assert_eq!(rows, numbers(&[&[7, 1], &[7, 2]]));
}

#[test]
fn should_store_the_rows_that_a_position_of_a_constant_leaves() {
    // Arrange
    let fixture = constant_fixture("constant_position_writes");
    let statements = [
        "INSERT INTO z2 SELECT 50 ORDER BY 1",
        "INSERT INTO z4 SELECT 2, b FROM z3 ORDER BY 1, a LIMIT 1",
        "CREATE TABLE made AS SELECT 9 AS n ORDER BY 1",
        "CREATE VIEW seen AS SELECT 3, b FROM z3 ORDER BY 1, b LIMIT 1",
        "CREATE MATERIALIZED VIEW kept AS SELECT 3, b FROM z3 ORDER BY 1, b LIMIT 1",
    ];
    let cases = [
        ("SELECT x FROM z2", numbers(&[&[50]])),
        ("SELECT x, y FROM z4", numbers(&[&[2, 2]])),
        ("SELECT n FROM made", numbers(&[&[9]])),
        ("SELECT * FROM seen", numbers(&[&[3, 1]])),
        ("SELECT * FROM kept", numbers(&[&[3, 1]])),
    ];

    // Act
    let written = statements.map(|sql| fixture.execute(sql).map(|_| ()));
    let results = cases.clone().map(|(sql, _)| fixture.rows(sql));

    // Assert
    for (sql, outcome) in statements.into_iter().zip(written) {
        assert!(outcome.is_ok(), "{sql}: {outcome:?}");
    }
    for ((sql, expected), rows) in cases.into_iter().zip(results) {
        assert_eq!(rows, expected, "{sql}");
    }
}

#[test]
fn should_count_a_set_operation_position_over_its_result() {
    // Arrange
    let fixture = constant_fixture("constant_position_sets");
    let cases = [
        (
            "SELECT 50 UNION ALL SELECT 2 ORDER BY 1",
            numbers(&[&[2], &[50]]),
        ),
        (
            "SELECT x FROM (SELECT 5 AS x) t UNION SELECT 1 ORDER BY x",
            numbers(&[&[1], &[5]]),
        ),
        (
            "SELECT a, b FROM z3 UNION ALL SELECT 9, 0 ORDER BY 2",
            numbers(&[&[9, 0], &[3, 1], &[2, 2]]),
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
fn should_read_an_integer_in_a_window_order_as_a_constant() {
    // Arrange
    let fixture = constant_fixture("constant_position_windows");

    // Act
    let windowed = fixture.rows("SELECT a, row_number() OVER (ORDER BY 1, a) FROM z3 ORDER BY 1");
    let aggregated = fixture.rows("SELECT string_agg(b::text, ',' ORDER BY 1, a) FROM z3");

    // Assert
    assert_eq!(windowed, numbers(&[&[2, 1], &[3, 2]]));
    assert_eq!(aggregated, vec![vec![Value::String("2,1".to_string())]]);
}

#[test]
fn should_sort_by_the_window_result_at_a_position() {
    // Arrange
    let fixture = constant_fixture("constant_position_window_result");

    // Act
    let rows = fixture.rows(
        "SELECT *, row_number() OVER (ORDER BY v), row_number() OVER (ORDER BY id DESC) \
         FROM src ORDER BY 4",
    );

    // Assert
    assert_eq!(
        rows,
        numbers(&[&[3, 20, 2, 1], &[2, 10, 1, 2], &[1, 30, 3, 3]])
    );
}
