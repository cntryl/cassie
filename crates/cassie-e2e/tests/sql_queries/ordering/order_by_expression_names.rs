//! `ORDER BY` sorts by an output column only when its bare name or position is
//! written. A name inside an expression is a column of the tables, then of the
//! outer query, and otherwise it names nothing.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn expression_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE s (id INT PRIMARY KEY, v INT)",
            "INSERT INTO s VALUES (1, 3), (2, 2), (3, 1)",
            "CREATE TABLE o (id INT PRIMARY KEY, k INT)",
            "INSERT INTO o VALUES (1, 1), (2, 3)",
        ],
    )
}

fn numbers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

#[test]
fn should_refuse_an_output_name_inside_an_order_expression() {
    // Arrange
    let fixture = expression_fixture("order_expression_output_name");
    let statements = [
        "SELECT v AS k FROM s ORDER BY k + 1",
        "SELECT v AS k FROM s ORDER BY abs(k - 2)",
        "SELECT v AS k FROM s ORDER BY k::TEXT",
        "SELECT v AS k FROM s ORDER BY CASE WHEN k > 1 THEN 0 ELSE 1 END",
        "SELECT v AS k FROM s ORDER BY v, k + 1",
        "SELECT v AS k, row_number() OVER (ORDER BY v) AS r FROM s ORDER BY r + 1",
        "SELECT v % 2 AS g, count(*) AS c FROM s GROUP BY v % 2 ORDER BY c + 1",
        "SELECT v % 2 AS g FROM s GROUP BY g ORDER BY g + 1",
        "SELECT DISTINCT v AS k FROM s ORDER BY k + 1",
        "SELECT 1 AS k ORDER BY k + 1",
    ];
    // A set operation sorts by its output columns alone.
    let set_operation = "SELECT v AS k FROM s UNION SELECT id FROM s ORDER BY k + 1";

    // Act
    let states = statements.map(|sql| fixture.error(sql).sql_state());
    let combined = fixture.execute(set_operation);

    // Assert
    for (sql, state) in statements.iter().zip(states) {
        assert_eq!(state, "42703", "{sql}");
    }
    assert!(combined.is_err(), "{set_operation}");
}

#[test]
fn should_read_the_outer_column_that_an_output_is_named_like() {
    // Arrange
    let fixture = expression_fixture("order_expression_outer_column");
    let statements: [(&str, &[&[i64]]); 4] = [
        (
            "SELECT o.id, (SELECT s.v AS k FROM s ORDER BY abs(s.v - k) LIMIT 1) AS q \
             FROM o ORDER BY 1",
            &[&[1, 1], &[2, 3]],
        ),
        (
            "SELECT o.id FROM o WHERE o.k IN \
             (SELECT s.v AS k FROM s ORDER BY abs(s.v - k) LIMIT 1) ORDER BY 1",
            &[&[1], &[2]],
        ),
        (
            "SELECT o.id FROM o WHERE 3 = \
             (SELECT s.v AS k FROM s ORDER BY abs(s.v - k) LIMIT 1) ORDER BY 1",
            &[&[2]],
        ),
        (
            "SELECT o.id, l.k FROM o, LATERAL \
             (SELECT s.v AS k FROM s ORDER BY abs(s.v - k) LIMIT 1) l ORDER BY 1",
            &[&[1, 1], &[2, 3]],
        ),
    ];

    // Act
    let rows = statements.map(|(sql, _)| fixture.rows(sql));
    fixture
        .execute(
            "DELETE FROM o WHERE 1 = \
             (SELECT s.v AS k FROM s ORDER BY abs(s.v - k) LIMIT 1)",
        )
        .expect("delete by an order over the outer column");
    let remaining = fixture.rows("SELECT id, k FROM o ORDER BY id");

    // Assert
    for ((sql, expected), rows) in statements.iter().zip(rows) {
        assert_eq!(rows, numbers(expected), "{sql}");
    }
    assert_eq!(remaining, numbers(&[&[2, 3]]));
}

#[test]
fn should_keep_ordering_by_columns_in_expressions_as_well_as_by_bare_outputs() {
    // Arrange
    let fixture = expression_fixture("order_expression_columns");
    let statements: [(&str, &[i64]); 13] = [
        ("SELECT v AS id FROM s ORDER BY id + 0", &[3, 2, 1]),
        ("SELECT v AS id FROM s ORDER BY abs(id - 3), id", &[1, 2, 3]),
        (
            "SELECT v + 100 AS v FROM s ORDER BY v + 0",
            &[101, 102, 103],
        ),
        ("SELECT v AS k FROM s ORDER BY k", &[1, 2, 3]),
        (
            "SELECT v AS k FROM s ORDER BY (k) DESC NULLS LAST",
            &[3, 2, 1],
        ),
        ("SELECT v AS k FROM s ORDER BY 1", &[1, 2, 3]),
        ("SELECT v + 1 AS k FROM s ORDER BY 1 DESC", &[4, 3, 2]),
        ("SELECT DISTINCT v AS k FROM s ORDER BY k DESC", &[3, 2, 1]),
        (
            "SELECT v AS k FROM s UNION SELECT id FROM s ORDER BY k DESC",
            &[3, 2, 1],
        ),
        (
            "SELECT v % 2 AS g FROM s GROUP BY v % 2 ORDER BY (v % 2) + 1",
            &[0, 1],
        ),
        (
            "SELECT count(*) AS c FROM s GROUP BY v % 2 ORDER BY count(*) + 1",
            &[1, 2],
        ),
        (
            "SELECT DISTINCT ON (v % 2) v AS k FROM s ORDER BY v % 2, k",
            &[2, 1],
        ),
        (
            "SELECT string_agg(id::TEXT, '' ORDER BY v)::INT AS v FROM s ORDER BY v",
            &[321],
        ),
    ];

    // Act
    let rows = statements.map(|(sql, _)| fixture.rows(sql));

    // Assert
    for ((sql, expected), rows) in statements.iter().zip(rows) {
        let expected = expected
            .iter()
            .map(|value| vec![Value::Int64(*value)])
            .collect::<Vec<_>>();
        assert_eq!(rows, expected, "{sql}");
    }
}
