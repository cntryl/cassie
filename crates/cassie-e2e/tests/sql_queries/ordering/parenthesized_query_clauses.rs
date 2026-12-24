//! A query in parentheses takes the `ORDER BY`, `LIMIT` and `OFFSET` written
//! after them as its own.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn parentheses_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
            "INSERT INTO src VALUES (1, 30), (2, 10), (3, 20)",
        ],
    )
}

fn column(values: &[i64]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::Int64(*value)])
        .collect()
}

#[test]
fn should_apply_the_clauses_after_a_parenthesized_query() {
    // Arrange
    let fixture = parentheses_fixture("parenthesized_order");
    let statements: [(&str, &[i64]); 12] = [
        ("(SELECT v FROM src) ORDER BY v", &[10, 20, 30]),
        ("(SELECT v FROM src) ORDER BY id;", &[30, 10, 20]),
        ("(SELECT v FROM src ORDER BY v) LIMIT 1 OFFSET 1", &[20]),
        ("(SELECT v FROM src LIMIT 2) ORDER BY v", &[10, 20]),
        (
            "(SELECT v FROM src ORDER BY v) FETCH FIRST 2 ROWS ONLY",
            &[10, 20],
        ),
        ("((SELECT v FROM src) ORDER BY v) LIMIT 2", &[10, 20]),
        (
            "(SELECT v FROM src UNION SELECT id FROM src) ORDER BY 1 DESC LIMIT 2",
            &[30, 20],
        ),
        ("(VALUES (3), (1), (2)) ORDER BY 1", &[1, 2, 3]),
        (
            "(WITH w AS (SELECT v FROM src) SELECT v FROM w) ORDER BY v DESC",
            &[30, 20, 10],
        ),
        (
            "WITH w AS (SELECT v FROM src) (SELECT v FROM w) ORDER BY v DESC",
            &[30, 20, 10],
        ),
        (
            "SELECT * FROM ((SELECT v FROM src) ORDER BY v LIMIT 2) x",
            &[10, 20],
        ),
        (
            "WITH w AS ((SELECT v FROM src) ORDER BY v LIMIT 2) SELECT * FROM w",
            &[10, 20],
        ),
    ];

    // Act
    let rows = statements.map(|(sql, _)| fixture.rows(sql));
    let by_position = fixture.rows("(SELECT id, v FROM src) ORDER BY 2 LIMIT 1");

    // Assert
    for ((sql, expected), rows) in statements.iter().zip(rows) {
        assert_eq!(rows, column(expected), "{sql}");
    }
    assert_eq!(by_position, vec![vec![Value::Int64(2), Value::Int64(10)]]);
}

#[test]
fn should_refuse_a_clause_given_both_inside_parentheses_as_after_them() {
    // Arrange
    let fixture = parentheses_fixture("parenthesized_twice");
    let statements = [
        ("(SELECT v FROM src ORDER BY v) ORDER BY v", "ORDER BY"),
        ("((SELECT v FROM src) ORDER BY v) ORDER BY v", "ORDER BY"),
        ("(SELECT v FROM src LIMIT 1) LIMIT 2", "LIMIT"),
        ("(SELECT v FROM src OFFSET 1) OFFSET 1", "OFFSET"),
    ];

    // Act
    let errors = statements.map(|(sql, _)| fixture.error(sql));

    // Assert
    for ((sql, clause), error) in statements.iter().zip(errors) {
        let expected = format!("multiple {clause} clauses not allowed");
        assert_eq!(error.sql_state(), "42601", "{sql}");
        assert!(error.to_string().contains(&expected), "{sql}: {error}");
    }
}

#[test]
fn should_refuse_other_text_after_a_parenthesized_query() {
    // Arrange
    let fixture = parentheses_fixture("parenthesized_junk");
    let statements = [
        "(SELECT v FROM src) zzz",
        "(SELECT v FROM src) WHERE v > 0",
        "SELECT 1 UNION (SELECT 2) zzz",
        "(SELECT 1) ORDER BY 1 UNION SELECT 2",
    ];

    // Act
    let outcomes = statements.map(|sql| fixture.execute(sql).is_err());

    // Assert
    assert_eq!(outcomes, [true; 4], "{statements:?}");
}
