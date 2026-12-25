//! `*` over a materialized view stands for its declared columns, also where the
//! view has no `id` column. Its stored rows have an identity of their own, which
//! no query may show (#2347). The expected rows are those of `PostgreSQL` 18.6.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: &[&str] = &[
    "CREATE TABLE g (x TEXT, y TEXT)",
    "INSERT INTO g VALUES ('a', 'b')",
    "CREATE TABLE e (id TEXT, w TEXT)",
    "INSERT INTO e VALUES ('a', 'w')",
    "CREATE MATERIALIZED VIEW listed AS SELECT x, y FROM g",
    "CREATE MATERIALIZED VIEW starred AS SELECT * FROM g",
    "CREATE MATERIALIZED VIEW single AS SELECT x FROM g",
    "CREATE VIEW over_listed AS SELECT * FROM listed",
    "CREATE VIEW over_starred (m, n) AS SELECT * FROM starred",
];

/// Queries and their single row.
const QUERIES: &[(&str, &str)] = &[
    ("SELECT * FROM listed", "a b"),
    ("SELECT * FROM starred", "a b"),
    ("WITH w AS (SELECT * FROM starred) SELECT * FROM w", "a b"),
    (
        "WITH w(m, n) AS (SELECT * FROM listed) SELECT * FROM w",
        "a b",
    ),
    (
        "WITH w(m, n) AS (SELECT * FROM starred) SELECT m, n FROM w",
        "a b",
    ),
    (
        "WITH w(m, n) AS (SELECT * FROM listed WHERE x = 'a') SELECT n, m FROM w",
        "b a",
    ),
    ("SELECT * FROM listed UNION SELECT * FROM starred", "a b"),
    ("SELECT * FROM starred INTERSECT SELECT x, y FROM g", "a b"),
    (
        "SELECT * FROM (SELECT * FROM listed UNION SELECT x, y FROM g) s",
        "a b",
    ),
    ("SELECT * FROM listed JOIN e ON e.id = listed.x", "a b a w"),
    ("SELECT * FROM over_listed", "a b"),
    ("SELECT x FROM over_listed", "a"),
    ("SELECT s.y FROM (SELECT * FROM over_listed) s", "b"),
    ("SELECT * FROM over_starred", "a b"),
    ("SELECT n FROM over_starred", "b"),
    (
        "SELECT w FROM e WHERE (id, 'b') IN (SELECT * FROM listed)",
        "w",
    ),
    ("SELECT w FROM e WHERE id IN (SELECT * FROM single)", "w"),
    ("SELECT (SELECT * FROM single)", "a"),
];

fn read(fixture: &SqlFixture, sql: &str) -> Result<Vec<String>, String> {
    let result = fixture.execute(sql).map_err(|error| error.to_string())?;
    let text = |value: &Value| match value {
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    };
    Ok(result
        .rows()
        .iter()
        .map(|row| row.iter().map(text).collect::<Vec<_>>().join(" "))
        .collect())
}

#[test]
fn should_read_the_declared_columns_of_a_materialized_view_through_a_star() {
    // Arrange
    let fixture = sql_fixture("materialized_stars", SETUP);

    // Act
    let actual: Vec<_> = QUERIES
        .iter()
        .map(|(sql, _)| (*sql, read(&fixture, sql)))
        .collect();

    // Assert
    let expected: Vec<_> = QUERIES
        .iter()
        .map(|(sql, row)| (*sql, Ok(vec![(*row).to_owned()])))
        .collect();
    assert_eq!(actual, expected);
}
