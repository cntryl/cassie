//! `HAVING` applies to the rows of each outer row, also when a correlated
//! subquery reads all of them at once.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

/// Customer 1 has seven orders, customer 2 has none, and customer 3 has one
/// without an amount.
const SETUP: [&str; 5] = [
    "CREATE TABLE c (id INT PRIMARY KEY)",
    "CREATE TABLE o (oid INT PRIMARY KEY, customer_id INT, x INT)",
    "INSERT INTO c VALUES (1), (2), (3)",
    "INSERT INTO o SELECT g, 1, 1 FROM generate_series(1, 7) AS s(g)",
    "INSERT INTO o VALUES (100, 3, NULL)",
];

/// The answers of PostgreSQL 18.6.
const CASES: [(&str, &str); 8] = [
    (
        "SELECT c.id, (SELECT count(*) FROM o WHERE o.customer_id = c.id HAVING count(*) < 5) FROM c ORDER BY 1",
        "1|- 2|0 3|1",
    ),
    (
        "SELECT c.id FROM c WHERE EXISTS (SELECT 1 FROM o WHERE o.customer_id = c.id HAVING count(*) = 0) ORDER BY 1",
        "2",
    ),
    (
        "SELECT c.id FROM c WHERE NOT EXISTS (SELECT 1 FROM o WHERE o.customer_id = c.id HAVING count(*) > 2) ORDER BY 1",
        "2 3",
    ),
    (
        "SELECT c.id, (SELECT count(*) FROM o WHERE o.customer_id = c.id HAVING sum(x) IS NULL) FROM c ORDER BY 1",
        "1|- 2|0 3|1",
    ),
    (
        "SELECT c.id, (SELECT count(*) FROM o WHERE o.customer_id = c.id HAVING count(*) <> 1) FROM c ORDER BY 1",
        "1|7 2|0 3|-",
    ),
    (
        "SELECT c.id, (SELECT sum(x) FROM o WHERE o.customer_id = c.id HAVING sum(x) > 100) FROM c ORDER BY 1",
        "1|- 2|- 3|-",
    ),
    (
        "SELECT c.id, (SELECT 1 FROM o WHERE o.customer_id = c.id HAVING count(*) > 5) FROM c ORDER BY 1",
        "1|1 2|- 3|-",
    ),
    (
        "SELECT c.id FROM c WHERE EXISTS (SELECT 1 FROM o WHERE o.customer_id = c.id GROUP BY x HAVING count(*) > 2) ORDER BY 1",
        "1",
    ),
];

/// The rows as text, or the error.
fn answer(fixture: &SqlFixture, sql: &str) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "-".to_owned(),
        Value::Int64(value) => value.to_string(),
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
fn should_apply_having_to_the_rows_of_each_outer_row() {
    // Arrange
    let fixture = sql_fixture("having-by-key", &SETUP);

    // Act
    let answers = CASES.map(|(sql, _)| answer(&fixture, sql));

    // Assert
    assert_eq!(answers, CASES.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_apply_having_to_each_outer_row_with_an_index_on_the_key() {
    // Arrange
    let fixture = sql_fixture("having-by-key-indexed", &SETUP);
    // Enough orders of others that the first rows are looked up in the index.
    for sql in [
        "INSERT INTO o SELECT g, g, 1 FROM generate_series(1000, 1599) AS s(g)",
        "CREATE INDEX o_customer ON o (customer_id)",
    ] {
        fixture.execute(sql).expect("index the key");
    }

    // Act
    let answers = CASES.map(|(sql, _)| answer(&fixture, sql));

    // Assert
    assert_eq!(answers, CASES.map(|(_, expected)| expected.to_owned()));
}
