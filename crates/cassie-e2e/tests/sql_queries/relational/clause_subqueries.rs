//! Subqueries in `DISTINCT ON` and in the arguments of `TABLESAMPLE`.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn clause_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
            "INSERT INTO src VALUES (1, 1), (2, 1), (3, 2)",
            "CREATE TABLE o (id INT PRIMARY KEY, r INT)",
            "INSERT INTO o VALUES (1, 0), (3, 100)",
        ],
    )
}

fn integers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

fn rows_of(fixture: &SqlFixture, sql: &str, params: Vec<Value>) -> Result<Vec<Vec<Value>>, String> {
    fixture
        .cassie
        .execute_sql(&fixture.session, sql, params)
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string())
}

#[test]
fn should_evaluate_a_subquery_in_distinct_on() {
    // Arrange
    let fixture = clause_fixture("distinct_on_subquery");

    // Act
    let compared = rows_of(
        &fixture,
        "SELECT DISTINCT ON (v = (SELECT max(v) FROM src)) id FROM src \
         ORDER BY v = (SELECT max(v) FROM src), id",
        Vec::new(),
    );
    let constant = rows_of(
        &fixture,
        "SELECT DISTINCT ON ((SELECT max(v) FROM src)) id FROM src \
         ORDER BY (SELECT max(v) FROM src), id",
        Vec::new(),
    );
    let correlated = rows_of(
        &fixture,
        "SELECT o.id, (SELECT DISTINCT ON (s.v = (SELECT max(m.v) FROM src m WHERE m.id = o.id)) \
                              s.id FROM src s \
                       ORDER BY s.v = (SELECT max(m.v) FROM src m WHERE m.id = o.id), s.id \
                       LIMIT 1) \
         FROM o ORDER BY o.id",
        Vec::new(),
    );

    // Assert
    assert_eq!(compared, Ok(integers(&[&[1], &[3]])));
    assert_eq!(constant, Ok(integers(&[&[1]])));
    assert_eq!(correlated, Ok(integers(&[&[1, 3], &[3, 1]])));
}

#[test]
fn should_bind_a_parameter_in_a_distinct_on_subquery() {
    // Arrange
    let fixture = clause_fixture("distinct_on_parameter");
    let sql = "SELECT DISTINCT ON (v = (SELECT $1::int)) id FROM src \
               ORDER BY v = (SELECT $1::int), id";

    // Act
    let ones = rows_of(&fixture, sql, vec![Value::Int64(1)]);
    let twos = rows_of(&fixture, sql, vec![Value::Int64(2)]);

    // Assert
    assert_eq!(ones, Ok(integers(&[&[3], &[1]])));
    assert_eq!(twos, Ok(integers(&[&[1], &[3]])));
}

#[test]
fn should_evaluate_a_subquery_in_a_sample_argument() {
    // Arrange
    let fixture = clause_fixture("sample_rate_subquery");
    let prepared = "SELECT count(*) FROM src TABLESAMPLE BERNOULLI ((SELECT $1::int))";

    // Act
    let rate = rows_of(
        &fixture,
        "SELECT count(*) FROM src TABLESAMPLE BERNOULLI ((SELECT 100))",
        Vec::new(),
    );
    let seeded = rows_of(
        &fixture,
        "SELECT count(*) FROM src TABLESAMPLE SYSTEM ((SELECT max(r) FROM o)) \
         REPEATABLE ((SELECT 1))",
        Vec::new(),
    );
    let all = rows_of(&fixture, prepared, vec![Value::Int64(100)]);
    let none = rows_of(&fixture, prepared, vec![Value::Int64(0)]);
    let out_of_range =
        fixture.error("SELECT count(*) FROM src TABLESAMPLE BERNOULLI ((SELECT 101))");

    // Assert
    assert_eq!(rate, Ok(integers(&[&[3]])));
    assert_eq!(seeded, Ok(integers(&[&[3]])));
    assert_eq!(all, Ok(integers(&[&[3]])));
    assert_eq!(none, Ok(integers(&[&[0]])));
    assert_eq!(out_of_range.sql_state(), "2202H", "{out_of_range}");
}

#[test]
fn should_read_the_outer_row_in_a_sample_argument() {
    // Arrange
    let fixture = clause_fixture("sample_rate_outer_row");

    // Act
    let subquery = rows_of(
        &fixture,
        "SELECT o.id, (SELECT count(*) FROM src \
                       TABLESAMPLE BERNOULLI ((SELECT m.r FROM o m WHERE m.id = o.id))) \
         FROM o ORDER BY o.id",
        Vec::new(),
    );
    let column = rows_of(
        &fixture,
        "SELECT o.id, (SELECT count(*) FROM src TABLESAMPLE BERNOULLI (o.r)) \
         FROM o ORDER BY o.id",
        Vec::new(),
    );
    let filtered = rows_of(
        &fixture,
        "SELECT o.id, (SELECT count(*) FROM src TABLESAMPLE BERNOULLI ((SELECT 100)) \
                       WHERE src.id <= o.id) \
         FROM o ORDER BY o.id",
        Vec::new(),
    );

    let unqualified = rows_of(
        &fixture,
        "SELECT o.id, (SELECT count(*) FROM src TABLESAMPLE BERNOULLI (r)) \
         FROM o ORDER BY o.id",
        Vec::new(),
    );
    let in_where = rows_of(
        &fixture,
        "SELECT id FROM o \
         WHERE (SELECT count(*) FROM src TABLESAMPLE BERNOULLI (o.r)) > 0",
        Vec::new(),
    );

    // Assert
    assert_eq!(unqualified, Ok(integers(&[&[1, 0], &[3, 3]])));
    assert_eq!(in_where, Ok(integers(&[&[3]])));
    assert_eq!(subquery, Ok(integers(&[&[1, 0], &[3, 3]])));
    assert_eq!(column, Ok(integers(&[&[1, 0], &[3, 3]])));
    assert_eq!(filtered, Ok(integers(&[&[1, 1], &[3, 3]])));
}

#[test]
fn should_read_the_outer_row_in_a_sample_argument_of_every_clause() {
    // Arrange
    let fixture = clause_fixture("sample_rate_every_clause");
    let sample = "TABLESAMPLE BERNOULLI ((SELECT m.r FROM o m WHERE m.id = o.id))";
    let exists = |id: i64, found: bool| vec![Value::Int64(id), Value::Bool(found)];
    // The writes come last, as they change what the queries read.
    let cases = [
        (
            format!("SELECT id FROM o WHERE id IN (SELECT src.id FROM src {sample})"),
            integers(&[&[3]]),
        ),
        (
            format!("SELECT id FROM o WHERE EXISTS (SELECT 1 FROM src {sample})"),
            integers(&[&[3]]),
        ),
        (
            format!("SELECT id FROM o GROUP BY id HAVING (SELECT count(*) FROM src {sample}) > 0"),
            integers(&[&[3]]),
        ),
        (
            format!("SELECT id FROM o ORDER BY (SELECT count(*) FROM src {sample}) DESC, id"),
            integers(&[&[3], &[1]]),
        ),
        (
            format!("SELECT id, EXISTS (SELECT 1 FROM src {sample}) FROM o ORDER BY id"),
            vec![exists(1, false), exists(3, true)],
        ),
        (
            format!(
                "SELECT o.id, s.id FROM o JOIN src s \
                 ON s.id = (SELECT count(*) FROM src {sample}) ORDER BY 1, 2"
            ),
            integers(&[&[3, 3]]),
        ),
        (
            format!(
                "SELECT id FROM o WHERE (SELECT count(*) FROM src c \
                 WHERE c.id IN (SELECT src.id FROM src {sample})) > 0"
            ),
            integers(&[&[3]]),
        ),
        (
            "SELECT id FROM o WHERE (SELECT count(*) FROM src TABLESAMPLE BERNOULLI (100) \
             REPEATABLE ((SELECT m.r FROM o m WHERE m.id = o.id))) > 0 ORDER BY id"
                .to_owned(),
            integers(&[&[1], &[3]]),
        ),
        (
            format!(
                "UPDATE o SET r = (SELECT count(*) FROM src {sample}) WHERE id = 1 RETURNING r"
            ),
            integers(&[&[0]]),
        ),
        (
            format!("DELETE FROM o WHERE (SELECT count(*) FROM src {sample}) > 0 RETURNING id"),
            integers(&[&[3]]),
        ),
    ];

    // Act
    let answers = cases
        .iter()
        .map(|(sql, _)| rows_of(&fixture, sql, Vec::new()))
        .collect::<Vec<_>>();

    // Assert
    let expected = cases.map(|(_, rows)| Ok::<_, String>(rows));
    assert_eq!(answers, expected);
}

#[test]
fn should_refuse_a_sampled_column_in_its_sample_argument() {
    // Arrange
    let fixture = clause_fixture("sample_rate_own_column");

    // Act
    let error = fixture.error("SELECT count(*) FROM src TABLESAMPLE BERNOULLI (v)");

    // Assert
    assert_eq!(error.sql_state(), "42703", "{error}");
}
