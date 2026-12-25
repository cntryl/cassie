//! A name or a position in `DISTINCT ON` means an output column first, then a
//! column of the source, and `ORDER BY` is matched by what each item reads.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn distinct_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE l (k INT, w INT)",
            "INSERT INTO l VALUES (1, 10), (2, 40), (3, 20), (4, 40)",
        ],
    )
}

fn numbers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

#[test]
fn should_read_an_output_name_in_distinct_on() {
    // Arrange
    let fixture = distinct_fixture("distinct_output_names");
    let pairs = numbers(&[&[10, 1], &[20, 3], &[40, 2]]);
    let values = numbers(&[&[10], &[20], &[40]]);
    let cases = [
        (
            "SELECT DISTINCT ON (x) w AS x, k FROM l ORDER BY x, k",
            pairs.clone(),
        ),
        (
            "SELECT DISTINCT ON (x) w / 40 AS x, k FROM l ORDER BY x, k",
            numbers(&[&[0, 1], &[1, 2]]),
        ),
        (
            "SELECT DISTINCT ON (k) w AS k, k AS w FROM l ORDER BY k, w DESC",
            numbers(&[&[10, 1], &[20, 3], &[40, 4]]),
        ),
        (
            "SELECT DISTINCT ON (k) w AS k, k AS w FROM l WHERE k < 4",
            pairs.clone(),
        ),
        ("SELECT DISTINCT ON (x) w AS x FROM l", values.clone()),
        ("SELECT DISTINCT ON (id) w AS id FROM l", values.clone()),
        (
            "SELECT DISTINCT ON (x) x.w AS x, x.k FROM l x ORDER BY x, k",
            pairs.clone(),
        ),
        (
            "SELECT DISTINCT ON (x) 1 AS x, k FROM l ORDER BY x, k",
            numbers(&[&[1, 1]]),
        ),
        (
            "SELECT DISTINCT ON (a) p.c AS a FROM (SELECT w AS c, k AS a FROM l) p \
             JOIN (SELECT k AS a FROM l) q ON p.a = q.a",
            values.clone(),
        ),
        // A name that reads the column of its own name is matched as before.
        (
            "SELECT DISTINCT ON (c) p.c FROM (SELECT w AS c FROM l) p \
             JOIN (SELECT k AS j FROM l) q ON q.j = 1 ORDER BY c",
            values,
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
fn should_count_a_position_in_distinct_on() {
    // Arrange
    let fixture = distinct_fixture("distinct_positions");
    let cases = [
        (
            "SELECT DISTINCT ON (1) w AS x, k FROM l ORDER BY 1, k DESC",
            numbers(&[&[10, 1], &[20, 3], &[40, 4]]),
        ),
        (
            "SELECT DISTINCT ON (2) k, w FROM l ORDER BY 2, 1",
            numbers(&[&[1, 10], &[3, 20], &[2, 40]]),
        ),
        (
            "SELECT DISTINCT ON (1) * FROM (SELECT k, w FROM l) s ORDER BY 1",
            numbers(&[&[1, 10], &[2, 40], &[3, 20], &[4, 40]]),
        ),
        // The output at the position is a constant, which is no position.
        (
            "SELECT DISTINCT ON (1) 5 AS x, k FROM l ORDER BY 1, k",
            numbers(&[&[5, 1]]),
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
fn should_sort_by_the_distinct_keys_that_order_by_leaves_out() {
    // Arrange
    let fixture = distinct_fixture("distinct_left_out");
    let pairs = numbers(&[&[10, 1], &[20, 3], &[40, 2], &[40, 4]]);
    let cases = [
        (
            "SELECT DISTINCT ON (w, k) w, k FROM l ORDER BY w",
            pairs.clone(),
        ),
        (
            "SELECT DISTINCT ON (w, k) w, k FROM l ORDER BY k, w",
            numbers(&[&[10, 1], &[40, 2], &[20, 3], &[40, 4]]),
        ),
        (
            "SELECT DISTINCT ON (w, k) w, k FROM l ORDER BY w, w DESC, k",
            pairs,
        ),
        (
            "SELECT DISTINCT ON (w) w FROM l",
            numbers(&[&[10], &[20], &[40]]),
        ),
        (
            "SELECT (SELECT DISTINCT ON (x) w AS x FROM l ORDER BY x DESC LIMIT 1)",
            numbers(&[&[40]]),
        ),
        (
            "SELECT v FROM (SELECT DISTINCT ON (x) w AS x, k AS v FROM l ORDER BY x, v DESC) s \
             ORDER BY v",
            numbers(&[&[1], &[3], &[4]]),
        ),
        (
            "SELECT DISTINCT ON (n) count(*) AS n, w FROM l GROUP BY w ORDER BY n, w",
            numbers(&[&[1, 10], &[2, 40]]),
        ),
        (
            "SELECT DISTINCT ON (x) w AS x, count(*) FROM l GROUP BY w ORDER BY x",
            numbers(&[&[10, 1], &[20, 1], &[40, 2]]),
        ),
        (
            "SELECT DISTINCT ON (n) count(*) AS n FROM l GROUP BY w",
            numbers(&[&[1], &[2]]),
        ),
    ];

    // Act
    let results = cases.clone().map(|(sql, _)| fixture.rows(sql));
    let named = fixture.rows("SELECT DISTINCT ON (u) upper('a') AS u, w FROM l ORDER BY u, w DESC");

    // Assert
    for ((sql, expected), rows) in cases.into_iter().zip(results) {
        assert_eq!(rows, expected, "{sql}");
    }
    assert_eq!(
        named,
        vec![vec![Value::String("A".to_string()), Value::Int64(40)]]
    );
}

#[test]
fn should_read_a_repeated_output_name_in_a_listed_derived_table() {
    // Arrange
    let fixture = distinct_fixture("distinct_repeated_names");
    let keys = "SELECT DISTINCT ON (a) w AS a, w AS a, k FROM l";

    // Act
    let first = fixture.rows(&format!(
        "SELECT x, y, z FROM ({keys} ORDER BY a DESC, k LIMIT 1) q(x, y, z)"
    ));
    let sorted = fixture.rows(&format!(
        "SELECT x, y, z FROM ({keys} ORDER BY a, k DESC) q(x, y, z) ORDER BY x"
    ));

    // Assert
    assert_eq!(first, numbers(&[&[40, 40, 2]]));
    assert_eq!(sorted, numbers(&[&[10, 10, 1], &[20, 20, 3], &[40, 40, 4]]));
}

#[test]
fn should_read_a_window_result_as_a_distinct_key() {
    // Arrange
    let fixture = distinct_fixture("distinct_window_key");

    // Act
    let rows = fixture
        .rows("SELECT DISTINCT ON (w) row_number() OVER (ORDER BY k) AS w, k FROM l ORDER BY w");
    let grouped = fixture
        .rows("SELECT DISTINCT ON (n) k, count(*) OVER (PARTITION BY w) AS n FROM l ORDER BY n, k");

    // Assert
    assert_eq!(rows, numbers(&[&[1, 1], &[2, 2], &[3, 3], &[4, 4]]));
    assert_eq!(grouped, numbers(&[&[1, 1], &[2, 2]]));
}

#[test]
fn should_refuse_distinct_on_keys_that_postgres_refuses() {
    // Arrange
    let fixture = distinct_fixture("distinct_refused");
    let cases = [
        ("SELECT DISTINCT ON (x) w AS x, k AS x FROM l", "42702"),
        ("SELECT DISTINCT ON (k) w AS k, * FROM l", "42702"),
        ("SELECT DISTINCT ON (3) k, w FROM l", "42P10"),
    ];
    let unmatched = [
        "SELECT DISTINCT ON (w) w, k FROM l ORDER BY k",
        "SELECT DISTINCT ON (x) w AS x, k FROM l ORDER BY k, x",
    ];

    // Act
    let errors = cases.map(|(sql, state)| (sql, state, fixture.error(sql)));
    let mismatches = unmatched.map(|sql| (sql, fixture.error(sql)));

    // Assert
    for (sql, state, error) in errors {
        assert_eq!(error.sql_state(), state, "{sql}: {error}");
    }
    for (sql, error) in mismatches {
        assert_eq!(error.sql_state(), "42P10", "{sql}: {error}");
        assert!(
            error
                .to_string()
                .contains("SELECT DISTINCT ON expressions must match initial ORDER BY expressions"),
            "{sql}: {error}"
        );
    }
}
