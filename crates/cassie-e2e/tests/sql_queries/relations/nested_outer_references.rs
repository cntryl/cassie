//! A subquery's own derived tables and CTEs can use the row of the outer query.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn fixture() -> SqlFixture {
    sql_fixture(
        "nested-outer-references",
        &[
            "CREATE TABLE riders (id BIGINT PRIMARY KEY, name TEXT, home BIGINT)",
            "CREATE TABLE trips (id BIGINT PRIMARY KEY, rider BIGINT, fare BIGINT)",
            "INSERT INTO riders VALUES (1, 'a', 3), (2, 'b', 1), (3, 'c', NULL)",
            "INSERT INTO trips VALUES (1, 1, 10), (2, 1, 20), (3, 1, 40), (4, 2, 5), (5, 2, 7)",
        ],
    )
}

/// The rows as text, or the error.
fn answer(fixture: &SqlFixture, sql: &str) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "-".to_owned(),
        Value::Int64(value) => value.to_string(),
        Value::String(value) => value.clone(),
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
fn should_read_the_outer_row_within_a_subquery_s_derived_table() {
    // Arrange
    let fixture = fixture();
    let cases = [
        (
            "SELECT r.id, (SELECT sum(t.fare)::bigint FROM (SELECT x.fare FROM trips x WHERE x.rider = r.id ORDER BY x.id DESC LIMIT 2) t) FROM riders r ORDER BY 1",
            "1|60 2|12 3|-",
        ),
        (
            "SELECT r.id, (SELECT t.c FROM (SELECT (SELECT count(*) FROM trips x WHERE x.rider = r.id) AS c) t) FROM riders r ORDER BY 1",
            "1|3 2|2 3|0",
        ),
        (
            "SELECT r.id FROM riders r WHERE EXISTS (SELECT 1 FROM (SELECT x.fare FROM trips x WHERE x.rider = r.id) t WHERE t.fare > 30)",
            "1",
        ),
        (
            "SELECT r.id FROM riders r WHERE 7 IN (SELECT t.fare FROM (SELECT x.fare FROM trips x WHERE x.rider = r.id) t)",
            "2",
        ),
        (
            "SELECT r.id, (SELECT count(*) FROM (SELECT x.id FROM trips x WHERE x.rider = r.id UNION ALL SELECT r.home) t) FROM riders r ORDER BY 1",
            "1|4 2|3 3|1",
        ),
        (
            "SELECT r.id, l.top FROM riders r CROSS JOIN LATERAL (SELECT max(t.fare) AS top FROM (SELECT x.fare FROM trips x WHERE x.rider = r.id) t) l ORDER BY 1",
            "1|40 2|7 3|-",
        ),
        (
            "SELECT r.id, (WITH own AS (SELECT x.fare FROM trips x WHERE x.rider = r.id) SELECT max(own.fare) FROM own) FROM riders r ORDER BY 1",
            "1|40 2|7 3|-",
        ),
        (
            "SELECT id, (SELECT max(t.fare) FROM (SELECT x.fare FROM trips x WHERE x.rider = riders.id) t) FROM riders ORDER BY 1",
            "1|40 2|7 3|-",
        ),
    ];

    // Act
    let answers = cases.map(|(sql, _)| answer(&fixture, sql));

    // Assert
    assert_eq!(answers, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_hide_the_same_from_clause_from_a_derived_table() {
    // Arrange
    let fixture = fixture();
    let queries = [
        "SELECT r.id FROM riders r CROSS JOIN (SELECT x.fare FROM trips x WHERE x.rider = r.id) t",
        "SELECT (SELECT count(*) FROM riders q CROSS JOIN (SELECT x.fare FROM trips x WHERE x.rider = q.id) t) FROM riders r",
        "WITH own AS (SELECT x.fare FROM trips x WHERE x.rider = r.id) SELECT r.id FROM riders r CROSS JOIN own",
    ];

    // Act
    let answers = queries.map(|sql| answer(&fixture, sql));

    // Assert
    let rejected = answers
        .each_ref()
        .map(|answer| answer.contains("unknown relation qualifier"));
    assert_eq!(rejected, [true; 3], "{answers:?}");
}

#[test]
fn should_use_outer_columns_as_constants_beside_an_aggregate() {
    // Arrange
    let fixture = fixture();
    let cases = [
        (
            "SELECT r.id, (SELECT count(*) + r.id FROM trips x WHERE x.rider = r.id) FROM riders r ORDER BY 1",
            "1|4 2|4 3|3",
        ),
        (
            "SELECT r.id, (SELECT r.name || count(*)::text FROM trips x WHERE x.rider = r.id) FROM riders r ORDER BY 1",
            "1|a3 2|b2 3|c0",
        ),
        (
            "SELECT r.id, l.n FROM riders r CROSS JOIN LATERAL (SELECT count(*) + r.id AS n FROM trips x WHERE x.rider = r.id) l ORDER BY 1",
            "1|4 2|4 3|3",
        ),
        (
            "SELECT r.id, l.name, l.n FROM riders r CROSS JOIN LATERAL (SELECT r.name, count(*) AS n FROM trips x WHERE x.rider = r.id) l ORDER BY 1",
            "1|a|3 2|b|2 3|c|0",
        ),
        (
            "SELECT r.id FROM riders r WHERE 4 IN (SELECT count(*) + r.id FROM trips x WHERE x.rider = r.id) ORDER BY 1",
            "1 2",
        ),
        (
            "SELECT r.id FROM riders r WHERE EXISTS (SELECT 1 FROM trips x WHERE x.rider = r.id HAVING count(*) > r.id) ORDER BY 1",
            "1",
        ),
    ];

    // Act
    let answers = cases.map(|(sql, _)| answer(&fixture, sql));

    // Assert
    assert_eq!(answers, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_still_require_a_subquery_to_group_its_own_columns() {
    // Arrange
    let fixture = fixture();
    let queries = [
        "SELECT r.id, (SELECT x.fare + count(*) FROM trips x WHERE x.rider = r.id) FROM riders r",
        "SELECT r.id, l.n FROM riders r CROSS JOIN LATERAL (SELECT r.id + fare + count(*) AS n FROM trips x WHERE x.rider = r.id) l",
        "SELECT r.id, l.fare FROM riders r CROSS JOIN LATERAL (SELECT x.fare, count(*) FROM trips x WHERE x.rider = r.id) l",
        "SELECT r.id, (SELECT count(*) FROM trips x WHERE x.rider = r.id HAVING id > 1) FROM riders r",
        "SELECT name, count(*) FROM riders",
    ];

    // Act
    let answers = queries.map(|sql| answer(&fixture, sql));

    // Assert
    let rejected = answers
        .each_ref()
        .map(|answer| answer.contains("must appear in the GROUP BY clause"));
    assert_eq!(rejected, [true; 5], "{answers:?}");
}
