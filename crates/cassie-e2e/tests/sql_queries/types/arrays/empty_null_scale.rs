//! Empty text, NULL order and numeric scale in array functions answer as
//! `PostgreSQL` does (#2081).

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn scaled(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE scaled (id INT, n NUMERIC[], tags TEXT[])",
            "INSERT INTO scaled VALUES (1, '{1.50,2.00}', string_to_array('', ','))",
        ],
    )
}

fn row(fixture: &SqlFixture, sql: &str) -> Vec<Value> {
    fixture.rows(sql).remove(0)
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

#[test]
fn should_split_empty_text_into_no_elements() {
    // Arrange
    let fixture = scaled("issue-2081-empty-text");
    let sql = "SELECT cardinality(string_to_array('', ',')), \
               cardinality(string_to_array('', NULL)), cardinality(string_to_array('', '')), \
               cardinality(string_to_array('', ',', '')), cardinality(string_to_array('a', '')), \
               cardinality(tags) FROM scaled";

    // Act
    let counted = row(&fixture, sql);

    // Assert
    assert_eq!(counted, [0, 0, 0, 0, 1, 0].map(Value::Int64));
}

#[test]
fn should_put_nulls_first_in_a_descending_array_sort() {
    // Arrange
    let fixture = scaled("issue-2081-null-order");
    let sql = "SELECT array_sort(ARRAY[1,NULL,3], true)::text, array_sort(ARRAY[1,NULL,3])::text, \
               array_sort(ARRAY[1,NULL,3], true, false)::text, \
               array_sort(ARRAY[1,NULL,3], false, true)::text";

    // Act
    let sorted = row(&fixture, sql);

    // Assert
    assert_eq!(
        sorted,
        ["{NULL,3,1}", "{1,3,NULL}", "{3,1,NULL}", "{NULL,1,3}"].map(text)
    );
}

#[test]
fn should_find_numeric_elements_whatever_their_scale() {
    // Arrange
    let fixture = scaled("issue-2081-numeric-scale");
    let sql = "SELECT n @> '{1.5}'::numeric[], n <@ ARRAY[1.5,2], n && ARRAY[2.0], \
               array_position(n, 2), array_positions(n, 2.0)::text, 2 = ANY(n), \
               n @> '{1.6}'::numeric[] FROM scaled";

    // Act
    let found = row(&fixture, sql);

    // Assert
    assert_eq!(
        found,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Int64(2),
            text("{2}"),
            Value::Bool(true),
            Value::Bool(false),
        ]
    );
}

#[test]
fn should_compare_constant_elements_by_value() {
    // Arrange
    let fixture = scaled("issue-2081-constants");
    let sql = "SELECT '{1.50}'::numeric[] @> '{1.5}'::numeric[], \
               array_positions('{1.50,1.5,2}'::numeric[], 1.500)::text, \
               ARRAY['{\"a\":1.0}'::jsonb] @> ARRAY['{\"a\":1}'::jsonb], \
               array_position(ARRAY['{\"a\":1.0}'::jsonb], '{\"a\":1}'::jsonb)";

    // Act
    let found = row(&fixture, sql);

    // Assert
    assert_eq!(
        found,
        vec![
            Value::Bool(true),
            text("{1,2}"),
            Value::Bool(true),
            Value::Int64(1),
        ]
    );
}

#[test]
fn should_give_no_bound_for_a_dimension_below_one() {
    // Arrange
    let fixture = scaled("issue-2081-bounds");
    let sql = "SELECT array_length(ARRAY[1,2], 0), array_length(ARRAY[1,2], -1), \
               array_lower(ARRAY[1,2], 0), array_upper(ARRAY[1,2], 0)";

    // Act
    let bounds = row(&fixture, sql);

    // Assert
    assert_eq!(bounds, vec![Value::Null; 4]);
}

#[test]
fn should_skip_null_elements_when_the_null_text_is_null() {
    // Arrange
    let fixture = scaled("issue-2081-null-text");
    let sql = "SELECT array_to_string(ARRAY[1,NULL,3], ',', NULL), \
               array_to_string(ARRAY[1,NULL,3], ',', '*')";

    // Act
    let joined = row(&fixture, sql);

    // Assert
    assert_eq!(joined, ["1,3", "1,*,3"].map(text));
}

#[test]
fn should_refuse_array_position_with_a_typed_mismatched_search_value() {
    // Arrange
    let fixture = scaled("issue-2285-array-position-type");

    // Act
    let position = fixture.error("SELECT array_position(ARRAY[2.0, 3.0], '2.000'::text)");
    let positions = fixture.error("SELECT array_positions(ARRAY[2.0, 3.0], '2.000'::text)");
    let untyped = row(
        &fixture,
        "SELECT array_position(ARRAY[2.0, 3.0], '2.000')",
    );

    // Assert
    assert_eq!(position.sql_state(), "42883");
    assert_eq!(positions.sql_state(), "42883");
    assert_eq!(untyped, vec![Value::Int64(1)]);
}
