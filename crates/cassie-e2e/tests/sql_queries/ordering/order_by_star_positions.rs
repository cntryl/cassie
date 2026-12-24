//! `ORDER BY <position>` counts the columns that `*` stands for. A table that
//! declares no `id` adds its row identity to them, which no position counts.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn position_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
            "INSERT INTO src VALUES (1, 30), (2, 10), (3, 20)",
            "CREATE TABLE nid (v INT, w TEXT)",
            "INSERT INTO nid VALUES (2, 'a'), (3, 'b'), (1, 'c')",
        ],
    )
}

fn numbers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

fn noted(rows: &[(i64, &str)]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|(v, w)| vec![Value::Int64(*v), Value::String((*w).to_string())])
        .collect()
}

/// The rows of `sql` without the leading row identity of `nid`.
fn without_identity(fixture: &SqlFixture, sql: &str) -> Vec<Vec<Value>> {
    let mut rows = fixture.rows(sql);
    for row in &mut rows {
        row.remove(0);
    }
    rows
}

#[test]
fn should_count_positions_over_the_columns_of_a_star() {
    // Arrange
    let fixture = position_fixture("star_positions");
    let cases = [
        (
            "SELECT * FROM src ORDER BY 2",
            numbers(&[&[2, 10], &[3, 20], &[1, 30]]),
        ),
        (
            "SELECT src.* FROM src ORDER BY 2 DESC",
            numbers(&[&[1, 30], &[3, 20], &[2, 10]]),
        ),
        (
            "SELECT * FROM src ORDER BY 1 DESC LIMIT 1",
            numbers(&[&[3, 20]]),
        ),
        (
            "SELECT v, * FROM src ORDER BY 2 DESC",
            numbers(&[&[20, 3, 20], &[10, 2, 10], &[30, 1, 30]]),
        ),
        (
            "SELECT *, v * 2 AS d FROM src ORDER BY 3",
            numbers(&[&[2, 10, 20], &[3, 20, 40], &[1, 30, 60]]),
        ),
        (
            "SELECT * FROM src a JOIN src b ON a.id = b.id ORDER BY 4",
            numbers(&[&[2, 10, 2, 10], &[3, 20, 3, 20], &[1, 30, 1, 30]]),
        ),
        (
            "SELECT a.*, b.v FROM src a JOIN src b ON a.id = b.id ORDER BY 3 DESC",
            numbers(&[&[1, 30, 30], &[3, 20, 20], &[2, 10, 10]]),
        ),
        (
            "SELECT * FROM (SELECT * FROM src) q ORDER BY 2",
            numbers(&[&[2, 10], &[3, 20], &[1, 30]]),
        ),
        (
            "WITH q AS (SELECT * FROM src) SELECT * FROM q ORDER BY 2",
            numbers(&[&[2, 10], &[3, 20], &[1, 30]]),
        ),
        (
            "SELECT DISTINCT * FROM src ORDER BY 2",
            numbers(&[&[2, 10], &[3, 20], &[1, 30]]),
        ),
        (
            "SELECT DISTINCT ON (v) * FROM src ORDER BY 2, 1",
            numbers(&[&[2, 10], &[3, 20], &[1, 30]]),
        ),
        (
            "SELECT * FROM src WHERE v < 30 UNION ALL SELECT * FROM src WHERE v = 30 ORDER BY 2",
            numbers(&[&[2, 10], &[3, 20], &[1, 30]]),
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
fn should_pass_over_the_row_identity_when_counting_positions() {
    // Arrange
    let fixture = position_fixture("star_positions_identity");
    let by_v = noted(&[(1, "c"), (2, "a"), (3, "b")]);
    let cases = [
        ("SELECT * FROM nid ORDER BY 1", by_v.clone()),
        (
            "SELECT * FROM nid ORDER BY 2 DESC",
            noted(&[(1, "c"), (3, "b"), (2, "a")]),
        ),
        ("SELECT nid.* FROM nid ORDER BY 1", by_v.clone()),
        ("SELECT * FROM nid x ORDER BY 1", by_v.clone()),
        (
            "SELECT * FROM (SELECT * FROM nid) q ORDER BY 1",
            by_v.clone(),
        ),
        (
            "SELECT * FROM nid WHERE v < 3 UNION ALL SELECT * FROM nid WHERE v = 3 ORDER BY 1",
            by_v,
        ),
    ];

    // Act
    let results = cases
        .clone()
        .map(|(sql, _)| without_identity(&fixture, sql));

    // Assert
    for ((sql, expected), rows) in cases.into_iter().zip(results) {
        assert_eq!(rows, expected, "{sql}");
    }
}

#[test]
fn should_sort_by_a_position_whose_name_a_later_column_takes() {
    // Arrange
    let fixture = position_fixture("star_positions_captured");

    // Act
    let rows = fixture.rows("SELECT w, v AS w FROM nid ORDER BY 1 DESC");

    // Assert
    assert_eq!(rows, by_name_descending());
}

/// The rows of `nid` as `(w, v)`, by `w` from last to first.
fn by_name_descending() -> Vec<Vec<Value>> {
    [("c", 1), ("b", 3), ("a", 2)]
        .map(|(w, v)| vec![Value::String(w.to_string()), Value::Int64(v)])
        .to_vec()
}

#[test]
fn should_sort_by_the_column_at_a_position_over_any_source() {
    // Arrange
    let fixture = position_fixture("star_positions_sources");
    let cases = [
        "SELECT w, v AS w FROM nid x ORDER BY 1 DESC",
        "SELECT w, v AS w FROM (SELECT v, w FROM nid) s ORDER BY 1 DESC",
        "WITH c AS (SELECT v, w FROM nid) SELECT w, v AS w FROM c ORDER BY 1 DESC",
        "SELECT w, v AS w FROM nid JOIN (SELECT 1 AS one) s ON true ORDER BY 1 DESC",
        "SELECT a.w, a.v AS w FROM nid a JOIN nid b ON a.v = b.v ORDER BY 1 DESC",
        "SELECT DISTINCT w, v AS w FROM nid ORDER BY 1 DESC",
        "SELECT nid.w, v AS w FROM nid ORDER BY 1 DESC",
    ];

    // Act
    let results = cases.map(|sql| fixture.rows(sql));

    // Assert
    for (sql, rows) in cases.into_iter().zip(results) {
        assert_eq!(rows, by_name_descending(), "{sql}");
    }
}

#[test]
fn should_sort_by_a_qualified_column_whose_name_an_output_takes() {
    // Arrange
    let fixture = position_fixture("star_positions_qualified");
    let cases = [
        "SELECT w, v AS w FROM nid ORDER BY nid.w DESC",
        "WITH c AS (SELECT v, w FROM nid) SELECT w, v AS w FROM c ORDER BY c.w DESC",
        "SELECT DISTINCT ON (nid.w) w, v AS w FROM nid ORDER BY nid.w DESC",
    ];

    // Act
    let results = cases.map(|sql| fixture.rows(sql));

    // Assert
    for (sql, rows) in cases.into_iter().zip(results) {
        assert_eq!(rows, by_name_descending(), "{sql}");
    }
}

#[test]
fn should_sort_by_a_starred_or_grouped_column_whose_name_an_output_takes() {
    // Arrange
    let fixture = position_fixture("star_positions_grouped");

    // Act
    let starred = without_identity(&fixture, "SELECT *, v AS w FROM nid ORDER BY 2 DESC");
    let grouped = fixture.rows("SELECT w, count(*) AS w FROM nid GROUP BY w ORDER BY 1 DESC");

    // Assert
    let expected = [(1, "c"), (3, "b"), (2, "a")].map(|(v, w)| {
        vec![
            Value::Int64(v),
            Value::String(w.to_string()),
            Value::Int64(v),
        ]
    });
    assert_eq!(starred, expected.to_vec());
    let groups = ["c", "b", "a"].map(|w| vec![Value::String(w.to_string()), Value::Int64(1)]);
    assert_eq!(grouped, groups.to_vec());
}

#[test]
fn should_refuse_a_position_beyond_the_last_column() {
    // Arrange
    let fixture = position_fixture("star_positions_refused");
    let cases = [
        ("SELECT * FROM src ORDER BY 3", 3),
        ("SELECT * FROM src ORDER BY 0", 0),
        ("SELECT * FROM nid ORDER BY 3", 3),
        ("SELECT v FROM src ORDER BY 2", 2),
        ("SELECT * FROM src UNION SELECT * FROM src ORDER BY 3", 3),
    ];

    // Act
    let errors = cases.map(|(sql, position)| (sql, position, fixture.error(sql)));

    // Assert
    for (sql, position, error) in errors {
        assert_eq!(error.sql_state(), "42P10", "{sql}: {error}");
        assert!(
            error.to_string().contains(&format!(
                "ORDER BY position {position} is not in select list"
            )),
            "{sql}: {error}"
        );
    }
}
