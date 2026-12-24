//! A `WITH` query applies `COALESCE` and its relatives to the columns of an
//! earlier one with their types, as the main query does (#2270, `PostgreSQL`
//! 18.6).

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn rows_of_a(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE a (id INT PRIMARY KEY, v INT)",
            "INSERT INTO a VALUES (1, 5), (2, 7)",
        ],
    )
}

fn integers(values: &[i64]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::Int64(*value)])
        .collect()
}

#[test]
fn should_default_an_aggregate_of_an_earlier_with_query() {
    // Arrange
    let fixture = rows_of_a("later-with-default");

    // Act
    let rows = fixture.rows(
        "WITH x AS (SELECT id FROM a), b AS (SELECT coalesce(max(id), 0) AS m FROM x) \
         SELECT m FROM b",
    );

    // Assert
    assert_eq!(rows, integers(&[2]));
}

#[test]
fn should_recurse_from_a_defaulted_aggregate_of_an_earlier_with_query() {
    // Arrange
    let fixture = rows_of_a("later-with-recursive");

    // Act
    let rows = fixture.rows(
        "WITH RECURSIVE x AS (SELECT id FROM a), \
         c AS (SELECT coalesce(min(id), 0) AS i FROM x \
               UNION ALL SELECT i + 1 FROM c WHERE i < 3) \
         SELECT i FROM c",
    );

    // Assert
    assert_eq!(rows, integers(&[1, 2, 3]));
}

#[test]
fn should_unify_conditional_functions_over_an_earlier_with_query() {
    // Arrange
    let fixture = rows_of_a("later-with-conditional");

    // Act
    let rows = fixture.rows(
        "WITH x AS (SELECT id FROM a), \
         b AS (SELECT greatest(max(id), 0) AS high, least(min(id), 10) AS low, \
               nullif(max(id), 2) AS none, coalesce(coalesce(max(id), 1), 0) AS nested FROM x) \
         SELECT high, low, none, nested FROM b",
    );

    // Assert
    assert_eq!(
        rows,
        vec![vec![
            Value::Int64(2),
            Value::Int64(1),
            Value::Null,
            Value::Int64(2),
        ]]
    );
}

#[test]
fn should_default_an_earlier_with_column_in_a_nested_query() {
    // Arrange
    let fixture = rows_of_a("later-with-nested");
    let cases: [(&str, &[i64]); 3] = [
        (
            "WITH x AS (SELECT id FROM a) \
             SELECT id FROM a WHERE id >= (SELECT coalesce(max(id), 0) FROM x)",
            &[2],
        ),
        (
            "WITH x AS (SELECT id FROM a), \
             b AS (SELECT m FROM (SELECT coalesce(max(id), 0) AS m FROM x) s) SELECT m FROM b",
            &[2],
        ),
        (
            "WITH x AS (SELECT id FROM a), \
             b AS (SELECT coalesce(max(id), 0) AS m FROM x \
                   UNION ALL SELECT coalesce(min(id), 0) FROM x) SELECT m FROM b ORDER BY m",
            &[1, 2],
        ),
    ];

    // Act
    let found = cases.map(|(sql, _)| fixture.execute(sql).map(|result| result.rows().to_vec()));

    // Assert
    for ((sql, expected), rows) in cases.iter().zip(found) {
        let rows = rows.unwrap_or_else(|error| panic!("{sql}: {error}"));
        assert_eq!(rows, integers(expected), "{sql}");
    }
}

#[test]
fn should_read_a_view_that_defaults_an_earlier_with_column() {
    // Arrange
    let fixture = rows_of_a("later-with-view");

    // Act
    let created = fixture.execute(
        "CREATE VIEW latest AS WITH x AS (SELECT id FROM a), \
         b AS (SELECT coalesce(max(id), 0) AS m FROM x) SELECT m FROM b",
    );
    let rows = created.map(|_| fixture.rows("SELECT m FROM latest"));

    // Assert
    assert_eq!(rows.expect("the view is created"), integers(&[2]));
}

#[test]
fn should_default_an_earlier_with_column_in_the_queries_of_a_write() {
    // Arrange
    let fixture = rows_of_a("later-with-write");
    let with = "WITH x AS (SELECT id FROM a), b AS (SELECT coalesce(max(id), 0) AS m FROM x)";

    // Act
    let results = [
        "INSERT INTO a (id, v) SELECT m + 100, m FROM b",
        "UPDATE a SET v = b.m FROM b WHERE a.id = 1",
        "DELETE FROM a USING b WHERE a.id = b.m",
    ]
    .map(|write| fixture.execute(&format!("{with} {write}")));
    let rows = fixture.rows("SELECT id, v FROM a ORDER BY id");

    // Assert
    for result in results {
        result.expect("the write runs");
    }
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(1), Value::Int64(102)],
            vec![Value::Int64(2), Value::Int64(7)],
        ]
    );
}

#[test]
fn should_refuse_types_that_do_not_match_over_an_earlier_with_query() {
    // Arrange
    let fixture = rows_of_a("later-with-mismatch");
    let statements = [
        "WITH x AS (SELECT id FROM a), b AS (SELECT coalesce(max(id), true) AS m FROM x) \
         SELECT m FROM b",
        "WITH x AS (SELECT id FROM a), b AS (SELECT greatest(max(id), true) AS m FROM x) \
         SELECT m FROM b",
        "WITH x AS (SELECT v FROM a), b AS (SELECT coalesce(v, true) AS m FROM x) SELECT m FROM b",
    ];

    // Act
    let errors = statements.map(|sql| fixture.error(sql).to_string());

    // Assert
    for (sql, error) in statements.iter().zip(&errors) {
        assert!(
            error.contains("COALESCE") || error.contains("GREATEST"),
            "{sql}: {error}"
        );
    }
}

#[test]
fn should_keep_a_literal_beside_an_earlier_with_column_in_a_sublink() {
    // Arrange
    let fixture = rows_of_a("later-with-literal");

    // Act
    let rows = fixture.rows(
        "WITH x AS (SELECT v FROM a) \
         SELECT count(*) FROM a WHERE EXISTS (SELECT coalesce(v, '0') FROM x)",
    );

    // Assert
    assert_eq!(rows, integers(&[2]));
}
