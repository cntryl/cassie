//! A function result keeps its declared return type through derived tables and
//! `WITH` queries.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const INT4_OID: i64 = 23;
const DATE_OID: i64 = 1082;

fn function_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
            "INSERT INTO held VALUES (1, 1)",
            "CREATE FUNCTION k() RETURNS INT AS '5'",
            "CREATE FUNCTION d() RETURNS DATE AS 'DATE ''2026-01-02'''",
            "CREATE FUNCTION add_one(x INT) RETURNS INT AS 'x + 1'",
            "CREATE FUNCTION yes() RETURNS BOOLEAN AS 'true'",
        ],
    )
}

fn number(value: i64) -> Vec<Vec<Value>> {
    vec![vec![Value::Int64(value)]]
}

type Case = (&'static str, Vec<Vec<Value>>);

fn outcomes(fixture: &SqlFixture, cases: &[Case]) -> Vec<Result<Vec<Vec<Value>>, String>> {
    cases
        .iter()
        .map(|(sql, _)| {
            fixture
                .execute(sql)
                .map(|result| result.rows().to_vec())
                .map_err(|error| error.to_string())
        })
        .collect()
}

#[test]
fn should_compute_with_a_function_column_of_a_derived_table() {
    // Arrange
    let fixture = function_fixture("derived_function_compute");
    let cases: Vec<Case> = vec![
        ("SELECT s.top + 1 FROM (SELECT k() AS top) s", number(6)),
        (
            "WITH s AS (SELECT k() AS top) SELECT s.top + 1 FROM s",
            number(6),
        ),
        (
            "SELECT CAST(s.t + 1 AS TEXT) FROM (SELECT d() AS t) s",
            vec![vec![Value::String("2026-01-03".to_string())]],
        ),
        (
            "SELECT s.top FROM (SELECT k() AS top) s WHERE s.top > 10",
            vec![],
        ),
        (
            "SELECT s.top FROM (SELECT k() AS top) s WHERE s.top < 10",
            number(5),
        ),
        (
            "SELECT s.top FROM (SELECT k() AS top) s WHERE s.top IN (5, 6)",
            number(5),
        ),
        (
            "SELECT s.top FROM (SELECT k() AS top) s WHERE s.top BETWEEN 1 AND 9",
            number(5),
        ),
        ("SELECT sum(s.top) FROM (SELECT k() AS top) s", number(5)),
        ("SELECT 1 FROM (SELECT yes() AS b) s WHERE s.b", number(1)),
    ];

    // Act
    let results = outcomes(&fixture, &cases);

    // Assert
    for ((sql, expected), result) in cases.iter().zip(results) {
        assert_eq!(result.as_ref(), Ok(expected), "{sql}");
    }
}

#[test]
fn should_type_function_columns_through_nested_sources() {
    // Arrange
    let fixture = function_fixture("derived_function_nested");
    let cases: Vec<Case> = vec![
        (
            "SELECT s.top + 1 FROM (SELECT add_one(v) AS top FROM held) s",
            number(3),
        ),
        (
            "SELECT s.top + 1 FROM (SELECT * FROM (SELECT k() AS top) z) s",
            number(6),
        ),
        (
            "SELECT s.top + 1 FROM (SELECT k() AS top UNION SELECT 1) s ORDER BY 1",
            vec![vec![Value::Int64(2)], vec![Value::Int64(6)]],
        ),
        (
            "SELECT s.top + h.v FROM held h JOIN (SELECT k() AS top) s ON s.top > h.v",
            number(6),
        ),
        ("SELECT x + 1 FROM (SELECT k()) s(x)", number(6)),
        ("SELECT s.k + 1 FROM (SELECT k()) s", number(6)),
        ("WITH s(x) AS (SELECT k()) SELECT x + 1 FROM s", number(6)),
        ("SELECT s.top + 1 FROM (VALUES (k())) s(top)", number(6)),
        (
            "SELECT s.top + 1 FROM held h, LATERAL (SELECT add_one(h.v) AS top) s",
            number(3),
        ),
    ];

    // Act
    let results = outcomes(&fixture, &cases);

    // Assert
    for ((sql, expected), result) in cases.iter().zip(results) {
        assert_eq!(result.as_ref(), Ok(expected), "{sql}");
    }
}

#[test]
fn should_write_a_function_column_of_a_derived_table() {
    // Arrange
    let fixture = function_fixture("derived_function_writes");

    // Act
    let written = [
        "UPDATE held SET v = held.v + s.top FROM (SELECT k() AS top) s WHERE held.id = 1",
        "INSERT INTO held SELECT s.top + 10, s.top + 1 FROM (SELECT k() AS top) s",
        "CREATE VIEW vk AS SELECT s.top + 1 AS n FROM (SELECT k() AS top) s",
        "CREATE TABLE ck AS SELECT s.top + 1 AS n FROM (SELECT k() AS top) s",
    ]
    .map(|sql| {
        fixture
            .execute(sql)
            .map(|_| ())
            .map_err(|error| format!("{sql}: {error}"))
    });
    let held = fixture.rows("SELECT id, v FROM held ORDER BY id");
    let view = fixture.rows("SELECT n + 1 FROM vk");
    let copied = fixture.rows("SELECT n + 1 FROM ck");

    // Assert
    assert_eq!(written, [Ok(()), Ok(()), Ok(()), Ok(())]);
    assert_eq!(
        held,
        vec![
            vec![Value::Int64(1), Value::Int64(6)],
            vec![Value::Int64(15), Value::Int64(6)],
        ]
    );
    assert_eq!(view, number(7));
    assert_eq!(copied, number(7));
}

#[test]
fn should_describe_function_columns_with_their_declared_types() {
    // Arrange
    let fixture = function_fixture("derived_function_types");
    let sql = "SELECT s.top, s.top + 1 AS up, s.t FROM (SELECT k() AS top, d() AS t) s";

    // Act
    let described = fixture.cassie.describe_sql(sql).map(|columns| {
        columns
            .into_iter()
            .map(|column| (column.name, column.type_oid))
            .collect::<Vec<_>>()
    });

    // Assert
    assert_eq!(
        described.map_err(|error| error.to_string()),
        Ok(vec![
            ("top".to_string(), INT4_OID),
            ("up".to_string(), INT4_OID),
            ("t".to_string(), DATE_OID),
        ])
    );
}
