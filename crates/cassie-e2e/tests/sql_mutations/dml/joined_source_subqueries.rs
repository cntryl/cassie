//! Subqueries of joined writes. One nested in the source has its own type, so
//! the write matches the rows that the same query selects (#2221). A `*` in a
//! derived table declares the columns it stands for, so a subquery that reads
//! them is not ambiguous (#2224). The expected values are those of PostgreSQL
//! 18.6.

use cassie::types::Value;

use super::support_sql_fixture::sql_fixture;

const RESET: [&str; 2] = [
    "DELETE FROM held",
    "INSERT INTO held VALUES (1, 1), (2, 2), (3, 3)",
];

const SETUP: [&str; 4] = [
    "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "INSERT INTO src VALUES (1, 10), (2, 20)",
    "INSERT INTO held VALUES (1, 1), (2, 2), (3, 3)",
];

/// Writes whose source reads a subquery through a `VALUES` list, with the value
/// of `v` in every row they leave.
const WRITES: [(&str, &[i64]); 6] = [
    (
        "DELETE FROM held USING (SELECT (SELECT max(column1) \
         FROM (VALUES ((SELECT max(v) FROM src))) z) AS m) q WHERE held.v < q.m",
        &[],
    ),
    (
        "DELETE FROM held USING (SELECT max(column1) AS m \
         FROM (VALUES ((SELECT max(v) FROM src))) z) q WHERE held.v < q.m",
        &[],
    ),
    (
        "UPDATE held SET v = q.m FROM (SELECT column1 + 1 AS m \
         FROM (VALUES ((SELECT 7))) z) q",
        &[8, 8, 8],
    ),
    (
        "WITH q AS (SELECT max(column1) AS m FROM (VALUES ((SELECT max(v) FROM src))) z) \
         DELETE FROM held USING q WHERE held.v < q.m",
        &[],
    ),
    (
        "WITH d AS (DELETE FROM held USING (SELECT column1 AS m \
         FROM (VALUES ((SELECT max(v) FROM src))) z) q WHERE held.v < q.m RETURNING held.id) \
         SELECT count(*) FROM d",
        &[],
    ),
    (
        "MERGE INTO held USING (SELECT column1 AS m \
         FROM (VALUES ((SELECT max(v) FROM src))) z) q ON held.v < q.m \
         WHEN MATCHED THEN DELETE",
        &[],
    ),
];

#[test]
fn should_match_rows_by_a_subquery_nested_in_the_source() {
    // Arrange
    let fixture = sql_fixture("joined-source-subquery", &SETUP);
    let expected = WRITES.map(|(sql, values)| {
        let rows = values.iter().map(|value| vec![Value::Int64(*value)]);
        (sql, rows.collect::<Vec<_>>())
    });

    // Act
    let outcomes = WRITES.map(|(sql, _)| {
        for statement in RESET.into_iter().chain([sql]) {
            fixture
                .execute(statement)
                .unwrap_or_else(|error| panic!("{statement}: {error}"));
        }
        (sql, fixture.rows("SELECT v FROM held ORDER BY id"))
    });

    // Assert
    assert_eq!(outcomes, expected);
}

/// Writes whose subquery reads a derived table with a `*`, with the value of
/// `v` in every row they leave.
const STARRED: [(&str, &[i64]); 6] = [
    (
        "MERGE INTO held USING src ON held.id = src.id WHEN MATCHED THEN \
         UPDATE SET v = (SELECT max(v) FROM (SELECT * FROM src) z)",
        &[20, 20, 3],
    ),
    (
        "MERGE INTO held USING src ON held.id = src.id WHEN MATCHED THEN \
         UPDATE SET v = (SELECT max(v) FROM (SELECT src.* FROM src) z)",
        &[20, 20, 3],
    ),
    (
        "MERGE INTO held USING src ON held.id = src.id WHEN MATCHED THEN \
         UPDATE SET v = (SELECT max(v) FROM (SELECT * FROM (SELECT * FROM src) y) z)",
        &[20, 20, 3],
    ),
    (
        "MERGE INTO held USING src ON held.id = src.id WHEN MATCHED THEN \
         UPDATE SET v = (SELECT max(v) FROM (SELECT * FROM (VALUES (5)) y(v)) z)",
        &[5, 5, 3],
    ),
    (
        "UPDATE held SET v = (SELECT max(v) FROM (SELECT * FROM src) z) \
         FROM src WHERE held.id = src.id",
        &[20, 20, 3],
    ),
    (
        "DELETE FROM held USING src WHERE held.id = src.id \
         AND held.v < (SELECT max(v) FROM (SELECT * FROM src) z)",
        &[3],
    ),
];

/// The derived table has no column `v`, so `v` names both relations.
const STILL_AMBIGUOUS: [&str; 2] = [
    "MERGE INTO held USING src ON held.id = src.id WHEN MATCHED THEN \
     UPDATE SET v = (SELECT max(v) FROM (SELECT v AS w FROM src) z)",
    "MERGE INTO held USING src ON held.id = src.id WHEN MATCHED THEN \
     UPDATE SET v = (SELECT max(v) FROM (SELECT * FROM src x(a, b)) z)",
];

#[test]
fn should_see_the_columns_of_a_star_in_a_derived_table() {
    // Arrange
    let fixture = sql_fixture("joined-star-source", &SETUP);
    let expected = STARRED.map(|(sql, values)| {
        let rows = values.iter().map(|value| vec![Value::Int64(*value)]);
        (sql, rows.collect::<Vec<_>>())
    });

    // Act
    let outcomes = STARRED.map(|(sql, _)| {
        for statement in RESET.into_iter().chain([sql]) {
            fixture
                .execute(statement)
                .unwrap_or_else(|error| panic!("{statement}: {error}"));
        }
        (sql, fixture.rows("SELECT v FROM held ORDER BY id"))
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_keep_a_column_ambiguous_that_a_derived_table_does_not_have() {
    // Arrange
    let fixture = sql_fixture("joined-star-ambiguous", &SETUP);
    let expected = STILL_AMBIGUOUS.map(|sql| (sql, "42702".to_string()));

    // Act
    let outcomes = STILL_AMBIGUOUS.map(|sql| {
        let state = fixture.error(sql).sql_state().to_string();
        (sql, state)
    });

    // Assert
    assert_eq!(outcomes, expected);
}
