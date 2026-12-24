//! A subquery nested in the source of a joined write has its own type, so the
//! write matches the rows that the same query selects (#2221). The expected
//! values are those of PostgreSQL 18.6.

use cassie::types::Value;

use super::support_sql_fixture::sql_fixture;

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
        for reset in [
            "DELETE FROM held",
            "INSERT INTO held VALUES (1, 1), (2, 2), (3, 3)",
            sql,
        ] {
            fixture
                .execute(reset)
                .unwrap_or_else(|error| panic!("{reset}: {error}"));
        }
        (sql, fixture.rows("SELECT v FROM held ORDER BY id"))
    });

    // Assert
    assert_eq!(outcomes, expected);
}
