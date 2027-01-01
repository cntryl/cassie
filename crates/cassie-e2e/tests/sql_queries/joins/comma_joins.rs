//! Relations listed with commas are joined by the conditions of `WHERE`.

use crate::support_sql_fixture::{sql_fixture_with_config, SqlFixture};
use cassie::config::CassieRuntimeConfig;

/// Five tables of 60 rows, `a (a1, a2)` to `e (e1, e2)`, where the product of
/// any three of them takes more memory than a query may use.
fn tables(label: &str) -> SqlFixture {
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    config.limits.query_memory_budget_bytes = 4 * 1024 * 1024;
    let fixture = sql_fixture_with_config(label, &[], config);
    for table in ["a", "b", "c", "d", "e"] {
        for sql in [
            format!("CREATE TABLE {table} ({table}1 INTEGER, {table}2 INTEGER)"),
            format!(
                "INSERT INTO {table} SELECT n, NULLIF(n % 10, 0) FROM generate_series(1, 60) AS s(n)"
            ),
        ] {
            fixture.execute(&sql).unwrap();
        }
    }
    fixture
}

fn answers(fixture: &SqlFixture, queries: &[&str]) -> Vec<String> {
    queries
        .iter()
        .map(|query| match fixture.execute(query) {
            Ok(result) => result
                .rows()
                .iter()
                .map(|row| format!("{row:?}"))
                .collect::<Vec<_>>()
                .join(" "),
            Err(error) => error.to_string(),
        })
        .collect()
}

/// Refs #2762
#[test]
fn should_join_comma_separated_tables_within_the_memory_budget() {
    // Arrange
    let fixture = tables("comma-join-memory");
    let from = "FROM a, b, c, d, e WHERE";
    let chain = "a1 = e1 AND b1 = d1 AND c1 = e1 AND d2 = 3 AND e1 < 3";
    let queries = [
        format!("SELECT count(*), sum(b1) {from} {chain}"),
        format!("SELECT n, s FROM (SELECT count(*) AS n, sum(b1) AS s {from} {chain}) q"),
        format!(
            "WITH q AS MATERIALIZED (SELECT b1 {from} {chain}) SELECT count(*), sum(b1) FROM q"
        ),
        format!(
            "SELECT count(*), sum(b1) {from} {chain} UNION SELECT count(*), sum(b1) {from} {chain}"
        ),
        format!("SELECT (SELECT count(*) {from} {chain} AND a2 <> o.n), 0 FROM (VALUES (99)) o(n)"),
    ];

    // Act
    let answers = answers(&fixture, &queries.each_ref().map(String::as_str));

    // Assert
    let row = "[Int64(12), Int64(336)]";
    assert_eq!(answers, [row, row, row, row, "[Int64(12), Int64(0)]"]);
}

/// Refs #2762
#[test]
fn should_keep_the_meaning_of_comma_separated_tables() {
    // Arrange
    let fixture = tables("comma-join-meaning");
    let queries = [
        // `NULL` matches nothing, also where an outer join put it.
        "SELECT count(*) FROM a, b, c WHERE a2 = b2 AND c1 = b1 AND a1 <= 10",
        "SELECT count(*) FROM a LEFT JOIN b ON a1 = b1 + 50, c WHERE b1 = c1",
        "SELECT count(*) FROM a LEFT JOIN b ON a1 = b1 + 50, c WHERE b1 IS NULL AND c1 = a1",
        "SELECT count(*) FROM a FULL JOIN b ON a1 = b1 + 50, c WHERE a1 = 7 AND c1 = a1",
        "SELECT * FROM a, b, c WHERE a1 = c1 AND c2 = b1 AND a1 = 13",
        // The name belongs to two tables.
        "SELECT count(*) FROM a x, a y WHERE a1 = 1",
        // A later condition keeps its rows from a division by zero.
        "SELECT count(*) FROM a, b WHERE a1 = b1 AND a1 > 5 AND 10 / (a1 - 5) > 0",
    ];

    // Act
    let answers = answers(&fixture, &queries);

    // Assert
    assert_eq!(answers[0], "[Int64(54)]");
    assert_eq!(answers[1], "[Int64(10)]");
    assert_eq!(answers[2], "[Int64(50)]");
    assert_eq!(answers[3], "[Int64(1)]");
    assert_eq!(
        answers[4],
        "[Int64(13), Int64(3), Int64(3), Int64(3), Int64(13), Int64(3)]"
    );
    assert!(answers[5].contains("ambiguous"), "{}", answers[5]);
    assert_eq!(answers[6], "[Int64(10)]");
}
