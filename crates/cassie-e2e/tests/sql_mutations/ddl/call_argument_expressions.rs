//! `CALL` computes each argument first, as PostgreSQL 18.6 does (#2249).
//! Expected values and codes are PostgreSQL 18.6's.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 4] = [
    "CREATE TABLE numbers (v INT)",
    "CREATE TABLE words (v TEXT)",
    "CREATE PROCEDURE add_number(a INT) AS 'INSERT INTO numbers (v) VALUES ($1)'",
    "CREATE PROCEDURE add_word(a TEXT) AS 'INSERT INTO words (v) VALUES ($1)'",
];

/// The one value that `call` stores in `table`.
fn stored(fixture: &SqlFixture, table: &str, call: &str) -> Value {
    fixture
        .execute(call)
        .unwrap_or_else(|error| panic!("{call}: {error}"));
    let rows = fixture.rows(&format!("SELECT v FROM {table}"));
    fixture
        .execute(&format!("DELETE FROM {table}"))
        .expect("clear");
    assert_eq!(rows.len(), 1, "{call}");
    rows[0][0].clone()
}

fn states(fixture: &SqlFixture, calls: &[&str]) -> Vec<String> {
    calls
        .iter()
        .map(|call| fixture.error(call).sql_state().to_owned())
        .collect()
}

#[test]
fn should_compute_an_arithmetic_call_argument() {
    // Arrange
    let fixture = sql_fixture("call-argument-sum", &SETUP);

    // Act
    let value = stored(&fixture, "numbers", "CALL add_number(1 + 1)");

    // Assert
    assert_eq!(value, Value::Int64(2));
}

#[test]
fn should_compute_operators_of_a_call_argument() {
    // Arrange
    let cases = [
        ("CALL add_number(2 * 3 + 1)", 7),
        ("CALL add_number((1 + 2) * 3)", 9),
        ("CALL add_number('12'::int + 1)", 13),
        ("CALL add_number(7 / 2)", 3),
        ("CALL add_number(1 + length('a' || 'bc'))", 4),
    ];
    let fixture = sql_fixture("call-argument-operators", &SETUP);

    // Act
    let values = cases.map(|(call, _)| stored(&fixture, "numbers", call));
    let word = stored(&fixture, "words", "CALL add_word('a' || 'bc')");

    // Assert
    assert_eq!(values, cases.map(|(_, value)| Value::Int64(value)));
    assert_eq!(word, Value::String("abc".to_owned()));
}

#[test]
fn should_read_a_value_written_without_parentheses() {
    // Arrange
    let fixture = sql_fixture("call-argument-keyword", &SETUP);
    let expected = [
        fixture.rows("SELECT current_user")[0][0].clone(),
        fixture.rows("SELECT current_schema()")[0][0].clone(),
    ];

    // Act
    let values = [
        stored(&fixture, "words", "CALL add_word(user)"),
        stored(&fixture, "words", "CALL add_word(current_schema)"),
    ];

    // Assert
    assert_eq!(values, expected);
}

#[test]
fn should_refuse_a_column_as_a_call_argument() {
    // Arrange
    let fixture = sql_fixture("call-argument-column", &SETUP);

    // Act
    let states = states(&fixture, &["CALL add_number(v)", "CALL add_number(v + 1)"]);
    let rows = fixture.rows("SELECT v FROM numbers");

    // Assert
    assert_eq!(states, ["42703", "42703"]);
    assert_eq!(rows, Vec::<Vec<Value>>::new());
}

#[test]
fn should_refuse_a_subquery_as_a_call_argument() {
    // Arrange
    let fixture = sql_fixture("call-argument-subquery", &SETUP);
    let calls = [
        "CALL add_number((SELECT 1))",
        "CALL add_number((SELECT 1) + 1)",
        "CALL add_number(1 IN (SELECT 1))",
        "CALL add_number(EXISTS (SELECT 1))",
    ];

    // Act
    let states = states(&fixture, &calls);

    // Assert
    assert_eq!(states, ["0A000"; 4]);
}

#[test]
fn should_refuse_an_aggregate_as_a_call_argument() {
    // Arrange
    let fixture = sql_fixture("call-argument-aggregate", &SETUP);
    let calls = ["CALL add_number(max(1))", "CALL add_number(count(*) + 1)"];

    // Act
    let states = states(&fixture, &calls);

    // Assert
    assert_eq!(states, ["42803"; 2]);
}

// Control: single values passed before the change.
#[test]
fn should_keep_passing_a_single_value() {
    // Arrange
    let fixture = sql_fixture("call-argument-single", &SETUP);

    // Act
    let values = [
        stored(&fixture, "numbers", "CALL add_number(-5)"),
        stored(&fixture, "numbers", "CALL add_number(abs(-3))"),
        stored(&fixture, "numbers", "CALL add_number(NULL)"),
    ];

    // Assert
    assert_eq!(values, [Value::Int64(-5), Value::Int64(3), Value::Null]);
}
