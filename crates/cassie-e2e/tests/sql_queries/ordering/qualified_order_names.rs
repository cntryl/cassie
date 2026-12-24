//! `ORDER BY` reads a qualified name as a column of that relation, never as an
//! output column whose name is the last part of it.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn order_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE o (id INT PRIMARY KEY, v INT)",
            "INSERT INTO o VALUES (1, 10), (3, 30)",
            "CREATE TABLE s (id INT PRIMARY KEY, v INT)",
            "INSERT INTO s VALUES (1, 3), (2, 2), (3, 1)",
            "CREATE TABLE n (w INT, v INT)",
            "INSERT INTO n VALUES (1, 3), (2, 2), (3, 1)",
            "CREATE TABLE k (k INT PRIMARY KEY)",
            "INSERT INTO k VALUES (1), (2), (3)",
        ],
    )
}

fn numbers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

#[test]
fn should_order_an_aliased_subquery_by_the_outer_column() {
    // Arrange
    let fixture = order_fixture("outer_order_select");
    let statements: [(&str, [&[i64]; 2]); 6] = [
        (
            "SELECT o.id, (SELECT x.id FROM s x ORDER BY x.v = o.id DESC LIMIT 1) AS q \
             FROM o ORDER BY 1",
            [&[1, 3], &[3, 1]],
        ),
        (
            "SELECT o.id, (SELECT x.id FROM s x WHERE x.id > 0 \
             ORDER BY abs(x.v - o.id), x.id LIMIT 1) AS q FROM o ORDER BY 1",
            [&[1, 3], &[3, 1]],
        ),
        (
            "SELECT o.id, (SELECT x.id FROM s x ORDER BY abs(x.v - o.id), x.id \
             LIMIT 1 OFFSET 2) AS q FROM o ORDER BY 1",
            [&[1, 1], &[3, 3]],
        ),
        (
            "SELECT o.id, (SELECT d.id FROM (SELECT x.id FROM s x \
             ORDER BY abs(x.v - o.id), x.id LIMIT 1) d) AS q FROM o ORDER BY 1",
            [&[1, 3], &[3, 1]],
        ),
        (
            "SELECT o.id, (SELECT x.v AS id FROM s x JOIN s y USING (v) \
             ORDER BY x.id = o.id DESC, x.id LIMIT 1) AS q FROM o ORDER BY 1",
            [&[1, 3], &[3, 1]],
        ),
        (
            "SELECT p.id, (SELECT x.id FROM s x ORDER BY abs(x.v - p.id) LIMIT 1) AS q \
             FROM o p ORDER BY 1",
            [&[1, 3], &[3, 1]],
        ),
    ];

    // Act
    let rows = statements.map(|(sql, _)| fixture.rows(sql));

    // Assert
    for ((sql, expected), rows) in statements.iter().zip(rows) {
        assert_eq!(rows, numbers(expected), "{sql}");
    }
}

#[test]
fn should_write_the_rows_that_a_correlated_order_picks() {
    // Arrange
    let fixture = order_fixture("outer_order_writes");

    // Act
    fixture
        .execute("UPDATE o SET v = (SELECT x.id FROM s x ORDER BY abs(x.v - o.id), x.id LIMIT 1)")
        .expect("update from a correlated order");
    let updated = fixture.rows("SELECT id, v FROM o ORDER BY id");
    fixture
        .execute(
            "DELETE FROM o WHERE 1 = \
             (SELECT x.id FROM s x ORDER BY abs(x.v - o.id), x.id LIMIT 1)",
        )
        .expect("delete by a correlated order");
    let remaining = fixture.rows("SELECT id, v FROM o ORDER BY id");

    // Assert
    assert_eq!(updated, numbers(&[&[1, 3], &[3, 1]]));
    assert_eq!(remaining, numbers(&[&[1, 3]]));
}

#[test]
fn should_read_the_outer_column_in_other_clauses_of_an_aliased_subquery() {
    // Arrange
    let fixture = order_fixture("outer_order_clauses");
    let statements: [(&str, [&[i64]; 2]); 5] = [
        (
            "SELECT o.id, (SELECT max(x.id) AS id FROM s x GROUP BY x.v > o.id \
             ORDER BY max(x.id) LIMIT 1) AS q FROM o ORDER BY 1",
            [&[1, 2], &[3, 3]],
        ),
        (
            "SELECT o.id, (SELECT max(x.id) AS id FROM s x GROUP BY x.v \
             HAVING x.v = o.id) AS q FROM o ORDER BY 1",
            [&[1, 3], &[3, 1]],
        ),
        (
            "SELECT o.id, (SELECT first_value(x.id) OVER \
             (ORDER BY abs(x.v - o.id), x.id) AS id FROM s x LIMIT 1) AS q FROM o ORDER BY 1",
            [&[1, 3], &[3, 1]],
        ),
        (
            "SELECT o.id, (SELECT DISTINCT ON (abs(x.v - o.id)) x.id FROM s x \
             ORDER BY abs(x.v - o.id), x.id LIMIT 1) AS q FROM o ORDER BY 1",
            [&[1, 3], &[3, 1]],
        ),
        (
            "SELECT o.id, l.id FROM o, LATERAL (SELECT x.id FROM s x \
             ORDER BY abs(x.v - o.id), x.id LIMIT 1) l ORDER BY 1",
            [&[1, 3], &[3, 1]],
        ),
    ];

    // Act
    let rows = statements.map(|(sql, _)| fixture.rows(sql));

    // Assert
    for ((sql, expected), rows) in statements.iter().zip(rows) {
        assert_eq!(rows, numbers(expected), "{sql}");
    }
}

#[test]
fn should_sort_by_the_column_of_a_table_whose_name_an_output_takes() {
    // Arrange
    let fixture = order_fixture("output_takes_column_name");
    let cases = [
        ("SELECT v AS id FROM s ORDER BY s.id", [3, 2, 1]),
        ("SELECT v AS id FROM s ORDER BY public.s.id", [3, 2, 1]),
        (
            "SELECT s.v AS id FROM s JOIN o ON o.id > 0 GROUP BY s.id, s.v ORDER BY s.id",
            [3, 2, 1],
        ),
        ("SELECT v AS id FROM s ORDER BY id", [1, 2, 3]),
    ];

    // Act
    let results = cases.map(|(sql, _)| fixture.rows(sql));
    let last = fixture.rows("SELECT v AS id FROM s ORDER BY s.id DESC LIMIT 1");

    // Assert
    for ((sql, expected), rows) in cases.into_iter().zip(results) {
        assert_eq!(rows, expected.map(|v| vec![Value::Int64(v)]), "{sql}");
    }
    assert_eq!(last, numbers(&[&[1]]));
}

#[test]
fn should_sort_groups_by_a_qualified_column_whose_name_an_output_takes() {
    // Arrange
    let fixture = order_fixture("qualified_group_order");
    let statements = [
        "SELECT id AS v FROM s GROUP BY id ORDER BY s.v",
        "SELECT x.id AS v FROM s x GROUP BY x.id ORDER BY x.v",
        "SELECT w AS v FROM n GROUP BY w, n.v ORDER BY n.v",
        "SELECT w AS v FROM n GROUP BY w, v ORDER BY n.v",
        "SELECT a.w AS v FROM n a JOIN k ON a.w = k.k GROUP BY w, v ORDER BY a.v",
    ];

    // Act
    let by_column = statements.map(|sql| fixture.rows(sql));
    let by_output = fixture.rows("SELECT id AS v FROM s GROUP BY id ORDER BY v");
    let ungrouped = fixture
        .error("SELECT count(*) AS v FROM n GROUP BY w ORDER BY n.v")
        .sql_state();

    // Assert
    for (sql, rows) in statements.iter().zip(by_column) {
        assert_eq!(rows, numbers(&[&[3], &[2], &[1]]), "{sql}");
    }
    assert_eq!(by_output, numbers(&[&[1], &[2], &[3]]));
    assert_eq!(ungrouped, "42803");
}

#[test]
fn should_refuse_a_qualified_name_that_only_an_output_has() {
    // Arrange
    let fixture = order_fixture("qualified_output_name");

    // Act
    let state = fixture
        .error("SELECT v AS id FROM s ORDER BY nope.id")
        .sql_state();

    // Assert
    assert_eq!(state, "42703");
}
