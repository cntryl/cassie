//! An unaliased function column has PostgreSQL's name in the query that reads
//! it, through any number of derived tables and `WITH` queries.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn name_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &["CREATE TABLE j (k INT)", "INSERT INTO j VALUES (5)"],
    )
}

fn text(value: &str) -> Value {
    Value::String(value.to_string())
}

fn column_names(fixture: &SqlFixture, sql: &str) -> Result<Vec<String>, String> {
    fixture
        .execute(sql)
        .map(|result| {
            result
                .columns()
                .iter()
                .map(|column| column.name.clone())
                .collect()
        })
        .map_err(|error| error.to_string())
}

#[test]
fn should_read_a_function_column_by_name_through_two_derived_tables() {
    // Arrange
    let fixture = name_fixture("derived_function_names");
    let cases = [
        (
            "SELECT q.\"coalesce\" FROM (SELECT * FROM (SELECT COALESCE(k, 0) FROM j) x) q",
            Value::Int64(5),
        ),
        (
            "SELECT q.\"array\"[1] FROM (SELECT * FROM (SELECT ARRAY[k] FROM j) x) q",
            Value::Int64(5),
        ),
        (
            "SELECT q.btrim FROM (SELECT * FROM (SELECT trim('  a ') FROM j) x) q",
            text("a"),
        ),
        (
            "SELECT q.upper FROM (SELECT * FROM (SELECT upper('a') FROM j) x) q",
            text("A"),
        ),
        (
            "SELECT q.btrim FROM (SELECT * FROM (SELECT * FROM \
             (SELECT TRIM(both 'x' from 'xax') FROM j) x) y) q",
            text("a"),
        ),
        (
            "SELECT q.\"coalesce\" FROM (SELECT COALESCE(k, 0) FROM j) q",
            Value::Int64(5),
        ),
        (
            "WITH x AS (SELECT COALESCE(k, 0) FROM j) \
             SELECT q.\"coalesce\" FROM (SELECT * FROM x) q",
            Value::Int64(5),
        ),
    ];

    // Act
    let results = cases.clone().map(|(sql, _)| {
        fixture
            .execute(sql)
            .map(|result| result.rows().to_vec())
            .map_err(|error| error.to_string())
    });

    // Assert
    for ((sql, expected), result) in cases.into_iter().zip(results) {
        assert_eq!(result, Ok(vec![vec![expected]]), "{sql}");
    }
}

#[test]
fn should_show_postgresql_names_for_derived_function_columns() {
    // Arrange
    let fixture = name_fixture("derived_function_headers");
    let list = "COALESCE(k, 0), trim(' a '), ARRAY[k], UPPER('a'), CAST(NullIf(k, 1) AS TEXT)";

    // Act
    let derived = column_names(&fixture, &format!("SELECT * FROM (SELECT {list} FROM j) x"));
    let with_query = column_names(
        &fixture,
        &format!("WITH x AS (SELECT {list} FROM j) SELECT * FROM x"),
    );
    let written = column_names(
        &fixture,
        "WITH w AS (INSERT INTO j VALUES (6) RETURNING ARRAY[k]) SELECT * FROM w",
    );

    // Assert
    let expected: Vec<String> = ["coalesce", "btrim", "array", "upper", "nullif"]
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(derived, Ok(expected.clone()));
    assert_eq!(with_query, Ok(expected));
    assert_eq!(written, Ok(vec!["array".to_string()]));
}
