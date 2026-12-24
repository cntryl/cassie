//! An output column can have the name of the table's alias. `ORDER BY`, `GROUP
//! BY` and `DISTINCT ON` read the output then, not the row of the table (#2299).

use cassie::types::Value;

use crate::support_sql_fixture::sql_fixture;

fn numbers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

#[test]
fn should_sort_by_an_output_that_has_the_name_of_the_table_alias() {
    // Arrange
    let fixture = sql_fixture(
        "output_named_like_alias",
        &[
            "CREATE TABLE l (k INT PRIMARY KEY, w INT)",
            "INSERT INTO l VALUES (1, 10), (2, 40), (3, 20), (4, 40)",
        ],
    );
    let ascending = numbers(&[&[10], &[20], &[40], &[40]]);
    let cases = [
        ("SELECT x.w AS x FROM l x ORDER BY x", ascending.clone()),
        ("SELECT w AS x FROM l x ORDER BY x", ascending.clone()),
        ("SELECT x.w + 0 AS x FROM l x ORDER BY x", ascending.clone()),
        (
            "SELECT x.w AS x FROM l x JOIN l y ON x.k = y.k ORDER BY x",
            ascending.clone(),
        ),
        (
            "SELECT x.w AS x FROM l x WHERE x.k > 1 ORDER BY x DESC",
            numbers(&[&[40], &[40], &[20]]),
        ),
        (
            "SELECT x.w AS x, x.k FROM l x ORDER BY x, k LIMIT 3",
            numbers(&[&[10, 1], &[20, 3], &[40, 2]]),
        ),
        (
            "SELECT max(x.w) AS x FROM l x GROUP BY k ORDER BY x",
            ascending,
        ),
        (
            "SELECT x.w AS x, count(*) FROM l x GROUP BY x.w ORDER BY x",
            numbers(&[&[10, 1], &[20, 1], &[40, 2]]),
        ),
        (
            "SELECT x.w AS x, count(*) FROM l x GROUP BY x ORDER BY 1",
            numbers(&[&[10, 1], &[20, 1], &[40, 2]]),
        ),
        (
            "SELECT DISTINCT ON (x) x.w AS x, x.k FROM l x ORDER BY x, k",
            numbers(&[&[10, 1], &[20, 3], &[40, 2]]),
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
fn should_sort_by_the_row_given_no_output_of_the_name_of_the_alias() {
    // Arrange
    let fixture = sql_fixture(
        "row_named_by_alias",
        &[
            "CREATE TABLE l (k INT PRIMARY KEY, w INT)",
            "INSERT INTO l VALUES (1, 10), (2, 40), (3, 20)",
        ],
    );

    // Act
    let rows = fixture.rows("SELECT x.w AS y FROM l x ORDER BY x DESC");

    // Assert
    assert_eq!(rows, numbers(&[&[20], &[40], &[10]]));
}
