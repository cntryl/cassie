//! The first part of a set operation names its columns, also when it has no
//! row (#2461). The expected values are those of PostgreSQL 18.6.

use cassie::types::Value;

use crate::support_sql_fixture::sql_fixture;

/// `e1` has no row. The other parts have other names, or the same names in
/// another order.
const SETUP: [&str; 8] = [
    "CREATE TABLE e1 (z TEXT, w INT)",
    "CREATE TABLE e2 (p TEXT, q INT)",
    "CREATE TABLE gi (id INT PRIMARY KEY, x TEXT, n INT)",
    "CREATE TABLE d3 (id TEXT, w TEXT)",
    "CREATE TABLE stored (a TEXT, b INT)",
    "INSERT INTO e2 VALUES ('s', 9)",
    "INSERT INTO gi VALUES (1, 'a', 10)",
    "INSERT INTO d3 VALUES ('i', 'v')",
];

const DERIVED: [(&str, &str); 11] = [
    (
        "SELECT s.z FROM (SELECT z, w FROM e1 UNION ALL SELECT z, w FROM e1 \
         UNION ALL SELECT p, q FROM e2) s",
        "s",
    ),
    (
        "SELECT w, z FROM (SELECT z, w FROM e1 UNION SELECT z, w FROM e1 \
         UNION SELECT p, q FROM e2) s",
        "9|s",
    ),
    (
        "SELECT w, z FROM (SELECT z, w FROM e1 UNION ALL SELECT z, w FROM e1 \
         UNION ALL SELECT z, w FROM e1 UNION ALL SELECT p, q FROM e2) s",
        "9|s",
    ),
    (
        "SELECT z FROM (SELECT z, w FROM e1 EXCEPT SELECT p, q FROM e2 \
         UNION ALL SELECT p, q FROM e2) s",
        "s",
    ),
    (
        "SELECT z FROM (SELECT z, w FROM e1 INTERSECT SELECT p, q FROM e2 \
         UNION ALL SELECT p, q FROM e2) s",
        "s",
    ),
    (
        "SELECT count(z), sum(w) FROM (SELECT z, w FROM e1 UNION ALL SELECT z, w FROM e1 \
         UNION ALL SELECT p, q FROM e2) s",
        "1|9",
    ),
    (
        "SELECT id, n FROM (SELECT id, n FROM gi WHERE false \
         UNION ALL SELECT id, n FROM gi WHERE false UNION ALL SELECT n, id FROM gi) s",
        "10|1",
    ),
    (
        "SELECT o, p FROM (SELECT * FROM gi WHERE false \
         UNION ALL SELECT n, x, id FROM gi) s(o, p, r)",
        "10|a",
    ),
    (
        "SELECT o, p FROM (SELECT x, n FROM gi WHERE false \
         UNION ALL SELECT upper(x), id FROM gi) s(o, p)",
        "A|1",
    ),
    (
        "SELECT id, w FROM (SELECT * FROM d3 WHERE id = 'q' \
         UNION ALL SELECT w AS k, id AS l FROM d3) s",
        "v|i",
    ),
    (
        "WITH c AS (SELECT z, w FROM e1) SELECT w FROM (SELECT * FROM c \
         UNION ALL SELECT * FROM c UNION ALL SELECT p, q FROM e2) s",
        "9",
    ),
];

/// Statements that keep the result, and the query that reads it.
const KEPT: [(&str, &str, &str); 4] = [
    (
        "CREATE VIEW seen AS SELECT z, w FROM e1 UNION ALL SELECT z, w FROM e1 \
         UNION ALL SELECT p, q FROM e2",
        "SELECT w, z FROM seen",
        "9|s",
    ),
    (
        "CREATE TABLE made AS SELECT w, z FROM (SELECT z, w FROM e1 \
         UNION ALL SELECT z, w FROM e1 UNION ALL SELECT p, q FROM e2) s",
        "SELECT w, z FROM made",
        "9|s",
    ),
    (
        "INSERT INTO stored SELECT z, w FROM (SELECT z, w FROM e1 \
         UNION ALL SELECT z, w FROM e1 UNION ALL SELECT p, q FROM e2) s",
        "SELECT a, b FROM stored",
        "s|9",
    ),
    (
        "UPDATE gi SET x = s.z FROM (SELECT z, w FROM e1 UNION ALL SELECT z, w FROM e1 \
         UNION ALL SELECT p, q FROM e2) s WHERE s.w = 9",
        "SELECT x, n FROM gi",
        "s|10",
    ),
];

fn text(rows: &[Vec<Value>]) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "NULL".to_owned(),
        Value::Int64(value) => value.to_string(),
        Value::String(value) => value.clone(),
        other => panic!("unexpected cell {other:?}"),
    };
    rows.iter()
        .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("|"))
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn should_name_a_set_operation_after_a_first_part_without_rows() {
    // Arrange
    let fixture = sql_fixture("set-names-derived", &SETUP);
    let expected = DERIVED.map(|(sql, rows)| (sql, rows.to_owned()));

    // Act
    let found = DERIVED.map(|(sql, _)| (sql, text(&fixture.rows(sql))));

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_name_a_with_query_after_a_first_part_without_rows() {
    // Arrange
    let fixture = sql_fixture("set-names-with", &SETUP);

    // Act
    let found = text(&fixture.rows(
        "WITH s AS (SELECT z, w FROM e1 UNION ALL SELECT z, w FROM e1 \
         UNION ALL SELECT p, q FROM e2) SELECT w, z FROM s WHERE w = 9",
    ));

    // Assert
    assert_eq!(found, "9|s");
}

#[test]
fn should_keep_the_values_of_a_set_operation_under_its_first_names() {
    // Arrange
    let fixture = sql_fixture("set-names-kept", &SETUP);
    let expected = KEPT.map(|(sql, _, rows)| (sql, rows.to_owned()));

    // Act
    let found = KEPT.map(|(sql, read, _)| {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        (sql, text(&fixture.rows(read)))
    });

    // Assert
    assert_eq!(found, expected);
}
