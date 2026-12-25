//! A quoted literal that `INSERT ... SELECT` or `MERGE` stores in a number
//! column is a number (#2302, `PostgreSQL` 18.6).

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn numbers(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE numbers (id INT, si SMALLINT, bi BIGINT, f DOUBLE PRECISION)",
            "CREATE TABLE src (k INT)",
            "INSERT INTO src VALUES (9)",
        ],
    )
}

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        if let Err(error) = fixture.execute(sql) {
            panic!("{sql}: {error}");
        }
    }
}

fn ids(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows("SELECT id FROM numbers ORDER BY id")
}

fn integers(values: &[i64]) -> Vec<Vec<Value>> {
    values.iter().map(|id| vec![Value::Int64(*id)]).collect()
}

#[test]
fn should_store_a_selected_literal_in_number_columns() {
    // Arrange
    let fixture = numbers("selected-literal-insert");

    // Act
    run(
        &fixture,
        &[
            "INSERT INTO numbers (id, si, bi, f) SELECT '5', '3', '4', '1.5'",
            "INSERT INTO numbers (id) SELECT ('6') FROM src ORDER BY k LIMIT 1",
            "WITH c AS (SELECT 1) INSERT INTO numbers (id) SELECT '7'",
            "INSERT INTO numbers (id) SELECT '8' AS v ON CONFLICT DO NOTHING",
        ],
    );
    let first = fixture.rows("SELECT id, si, bi, f FROM numbers WHERE id = 5");

    // Assert
    assert_eq!(
        first,
        vec![vec![
            Value::Int64(5),
            Value::Int64(3),
            Value::Int64(4),
            Value::Float64(1.5),
        ]]
    );
    assert_eq!(ids(&fixture), integers(&[5, 6, 7, 8]));
}

#[test]
fn should_store_a_literal_that_merge_inserts_into_a_number_column() {
    // Arrange
    let fixture = numbers("selected-literal-merge");

    // Act
    run(
        &fixture,
        &[
            "MERGE INTO numbers USING (SELECT 9 AS k) s ON s.k = numbers.id \
           WHEN NOT MATCHED THEN INSERT (id, si, bi, f) VALUES (s.k, '9', '10', '2.5')",
        ],
    );
    let stored = fixture.rows("SELECT id, si, bi, f FROM numbers");

    // Assert
    assert_eq!(
        stored,
        vec![vec![
            Value::Int64(9),
            Value::Int64(9),
            Value::Int64(10),
            Value::Float64(2.5),
        ]]
    );
}

#[test]
fn should_refuse_a_selected_literal_that_is_no_number() {
    // Arrange
    let fixture = numbers("selected-literal-invalid");
    let statements = [
        ("22P02", "INSERT INTO numbers (id) SELECT 'x'"),
        ("22P02", "INSERT INTO numbers (id) SELECT '1.5' FROM src"),
        ("22003", "INSERT INTO numbers (id, si) SELECT 1, '70000'"),
        (
            "22P02",
            "MERGE INTO numbers USING (SELECT 9 AS k) s ON s.k = numbers.id \
             WHEN NOT MATCHED THEN INSERT (id, si) VALUES (s.k, 'x')",
        ),
    ];

    // Act
    let states = statements.map(|(_, sql)| fixture.error(sql).sql_state());

    // Assert
    for ((expected, sql), state) in statements.iter().zip(&states) {
        assert_eq!(state, expected, "{sql}");
    }
    assert_eq!(ids(&fixture), integers(&[]));
}

#[test]
fn should_distinguish_identical_literals_at_different_order_positions() {
    // Arrange
    let fixture = numbers("ordered-literal-positions");
    fixture
        .execute("CREATE TABLE pairs (id INT, label TEXT)")
        .expect("pairs");

    // Act
    let ordered_text = fixture.execute("INSERT INTO pairs SELECT '11', '11' FROM src ORDER BY 2");
    let ordered_number = fixture.error("INSERT INTO pairs SELECT '11', '11' FROM src ORDER BY 1");

    // Assert
    ordered_text.expect("the first literal takes the column type");
    assert_eq!(ordered_number.sql_state(), "42804");
}

#[test]
fn should_refuse_a_literal_that_the_query_reads_as_text() {
    // Arrange
    let fixture = numbers("selected-literal-text");
    let statements = [
        "INSERT INTO numbers (id) SELECT '40' UNION SELECT '41'",
        "INSERT INTO numbers (id) SELECT DISTINCT '50' FROM src",
        "INSERT INTO numbers (id) SELECT '60' FROM src ORDER BY 1",
        "INSERT INTO numbers (id) SELECT '70' AS v ORDER BY v",
        "INSERT INTO numbers (id) SELECT '80' FROM src GROUP BY 1",
    ];

    // Act
    let states = statements.map(|sql| fixture.error(sql).sql_state());

    // Assert
    for (sql, state) in statements.iter().zip(&states) {
        assert_eq!(*state, "42804", "{sql}");
    }
}
