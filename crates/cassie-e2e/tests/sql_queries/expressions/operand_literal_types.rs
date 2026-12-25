//! A quoted literal in an array or boolean function takes the type of the other
//! operand (#2303).

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn operands(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE operands (id INT, flags BOOLEAN[], b BOOLEAN, n INT[], s TEXT[], \
             iv INTERVAL[], mc MACADDR[], d DATE[], ts TIMESTAMP[], tz TIMESTAMPTZ[])",
            "INSERT INTO operands VALUES (1, '{t,f}', TRUE, '{1,2}', '{a,b}', '{\"1 day\"}', \
             '{08:00:2b:01:02:03}', '{2026-01-02}', '{2026-01-02 03:00:00}', \
             '{2026-01-02 03:00:00+00}')",
        ],
    )
}

fn row(fixture: &SqlFixture, items: &str) -> Vec<Value> {
    fixture
        .rows(&format!("SELECT {items} FROM operands"))
        .remove(0)
}

fn numbers(values: &[i64]) -> Vec<Value> {
    values.iter().map(|value| Value::Int64(*value)).collect()
}

fn texts(values: &[&str]) -> Vec<Value> {
    values
        .iter()
        .map(|value| Value::String((*value).to_owned()))
        .collect()
}

#[test]
fn should_find_a_quoted_literal_as_an_element_of_the_array() {
    // Arrange
    let fixture = operands("operand-literal-position");

    // Act
    let found = row(
        &fixture,
        "array_position(flags, 't'), array_position(n, '2'), array_position(ARRAY[1, 2], '2'), \
         array_position(iv, '1 day'), array_position(mc, '08:00:2b:01:02:03'), \
         array_position(tz, '2026-01-02 03:00+00'), array_position(ts, '2026-01-02 03:00'), \
         array_position(d, '20260102')",
    );
    let positions = row(&fixture, "array_positions(flags, 'f')::text");

    // Assert
    assert_eq!(found, numbers(&[1, 2, 2, 1, 1, 1, 1, 1]));
    assert_eq!(positions, texts(&["{2}"]));
}

#[test]
fn should_find_a_date_constant_in_an_array_column() {
    // Arrange
    let fixture = operands("operand-literal-date-constant");

    // Act
    let found = row(
        &fixture,
        "array_position(d, DATE '2026-01-02'), \
         array_position(ts, TIMESTAMP '2026-01-02 03:00:00')",
    );

    // Assert
    assert_eq!(found, numbers(&[1, 1]));
}

#[test]
fn should_join_a_quoted_literal_to_an_array_as_its_type() {
    // Arrange
    let fixture = operands("operand-literal-join");

    // Act
    let joined = row(
        &fixture,
        "array_append(flags, 't')::text, array_prepend('f', flags)::text, \
         array_cat(flags, '{t}')::text, array_cat('{f}', flags)::text",
    );

    // Assert
    assert_eq!(joined, texts(&["{t,f,t}", "{f,t,f}", "{t,f,t}", "{f,t,f}"]));
}

#[test]
fn should_read_a_quoted_literal_beside_containment_as_an_array() {
    // Arrange
    let fixture = operands("operand-literal-containment");
    let filters = [
        "flags @> '{t}'",
        "'{t}' <@ flags",
        "flags && '{t}'",
        "'{t,f}' @> flags",
        "n @> '{1}'",
        "ARRAY[1, 2] @> '{2}'",
        "'{1,2,3}' @> n",
    ];

    // Act
    let found =
        filters.map(|filter| fixture.rows(&format!("SELECT id FROM operands WHERE {filter}")));

    // Assert
    for (filter, rows) in filters.iter().zip(&found) {
        assert_eq!(rows, &vec![numbers(&[1])], "{filter}");
    }
}

#[test]
fn should_compare_the_arguments_of_nullif_as_booleans() {
    // Arrange
    let fixture = operands("operand-literal-nullif");

    // Act
    let values = row(&fixture, "NULLIF(b, 't'), NULLIF(b, 'f'), NULLIF('t', b)");

    // Assert
    assert_eq!(values, vec![Value::Null, Value::Bool(true), Value::Null]);
}

#[test]
fn should_report_text_that_is_no_boolean_as_invalid_input() {
    // Arrange
    let fixture = operands("operand-literal-invalid");
    let statements = [
        "SELECT id FROM operands WHERE b = 'maybe'",
        "SELECT id FROM operands WHERE 'maybe' <> b",
        "SELECT id FROM operands WHERE b IN ('t', 'maybe')",
        "SELECT id FROM operands WHERE (id = 1) = 'maybe'",
        "SELECT NULLIF(b, 'maybe') FROM operands",
        "SELECT array_position(flags, 'maybe') FROM operands",
    ];

    // Act
    let states = statements.map(|sql| fixture.error(sql).sql_state());

    // Assert
    for (sql, state) in statements.iter().zip(&states) {
        assert_eq!(*state, "22P02", "{sql}");
    }
}

#[test]
fn should_keep_a_literal_of_a_text_array_as_text() {
    // Arrange
    let fixture = operands("operand-literal-text");

    // Act
    let position = row(&fixture, "array_position(s, 'b')");
    let joined = row(&fixture, "array_append(s, 'c')::text");

    // Assert
    assert_eq!(position, numbers(&[2]));
    assert_eq!(joined, texts(&["{a,b,c}"]));
}
