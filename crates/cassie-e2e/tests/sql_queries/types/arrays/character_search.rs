//! A search in an array of `CHAR(n)` compares as `CHAR` does, without trailing
//! blanks (#2303). Expected answers are those of `PostgreSQL` 18.6.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn chars(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE chars (id INT, c CHAR(3)[], v VARCHAR(3)[], cs CHAR(3), \
             vs VARCHAR(3), xs TEXT)",
            "INSERT INTO chars VALUES (1, '{a,bb}', '{a,bb}', 'bb', 'bb ', 'bb ')",
        ],
    )
}

/// The value of each expression as text, or `-` for NULL.
fn values<const N: usize>(label: &str, cases: [(&str, &str); N]) -> [String; N] {
    let fixture = chars(label);
    cases.map(|(expression, _)| {
        let sql = format!("SELECT ({expression})::text FROM chars");
        match fixture.rows(&sql).remove(0).remove(0) {
            Value::Null => "-".to_owned(),
            Value::String(value) => value,
            other => format!("{other:?}"),
        }
    })
}

#[test]
fn should_find_the_position_of_a_constant_in_a_char_array() {
    // Arrange
    let cases = [
        ("array_position(c, 'a')", "1"),
        ("array_position(c, 'a  ')", "1"),
        ("array_position(c, 'bb')", "2"),
        ("array_position(c, 'bb ')", "2"),
        ("array_position(c, 'a', 2)", "-"),
        ("array_position(c, 'cccc')", "-"),
        ("array_positions(c, 'bb')", "{2}"),
        ("array_position(c || c, 'bb ', 3)", "4"),
        ("array_position(ARRAY['a', 'bb']::char(3)[], 'bb')", "2"),
        ("array_position(ARRAY[cs, 'q'], 'bb ')", "1"),
    ];

    // Act
    let values = values("char-array-position", cases);

    // Assert
    assert_eq!(values, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_compare_a_constant_with_each_element_of_a_char_array() {
    // Arrange
    let cases = [
        ("'a' = ANY(c)", "true"),
        ("'bb ' = ANY(c)", "true"),
        ("'cccc' = ANY(c)", "false"),
        ("'bb' <> ALL(c)", "false"),
        ("'b' < ANY(c)", "true"),
        ("'bb' >= ALL(c)", "true"),
        ("'bb' = ANY(ARRAY(SELECT cs FROM chars))", "true"),
        ("NULL = ANY(c)", "-"),
    ];

    // Act
    let values = values("char-array-quantified", cases);

    // Assert
    assert_eq!(values, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_compare_the_elements_of_two_char_arrays() {
    // Arrange
    let cases = [
        ("c @> '{a}'", "true"),
        ("'{\"bb \"}' <@ c", "true"),
        ("c && '{x,a}'", "true"),
        ("c <@ '{a,bb,c}'", "true"),
        ("'{a}' @> c", "false"),
        ("c @> '{cccc}'", "false"),
        ("c @> '{NULL}'", "false"),
        ("c @> ARRAY['a']::bpchar[]", "true"),
        ("c && ARRAY['bb']::char(5)[]", "true"),
        ("c @> ARRAY[cs]", "true"),
    ];

    // Act
    let values = values("char-array-containment", cases);

    // Assert
    assert_eq!(values, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_search_a_char_array_for_the_value_of_a_column() {
    // Arrange
    let cases = [
        ("array_position(c, cs)", "2"),
        ("array_position(c, vs)", "2"),
        ("array_position(c, xs)", "2"),
        ("array_position(c, xs || ' ')", "2"),
        ("cs = ANY(c)", "true"),
        ("vs = ANY(c)", "true"),
        ("cs <> ALL(c)", "false"),
        ("cs::text = ANY(c)", "true"),
        ("'bb'::char(5) = ANY(c)", "true"),
        // A text value keeps its trailing blank.
        ("xs = ANY(c)", "false"),
    ];

    // Act
    let values = values("char-array-columns", cases);

    // Assert
    assert_eq!(values, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_keep_the_blanks_of_a_constant_that_joins_a_char_array() {
    // Arrange
    let cases = [
        ("array_append(c, 'a ')", "{\"a  \",\"bb \",\"a \"}"),
        ("array_prepend('a ', c)", "{\"a \",\"a  \",\"bb \"}"),
        ("array_append(c, 'cccc')", "{\"a  \",\"bb \",cccc}"),
        ("array_cat(c, '{a}')", "{\"a  \",\"bb \",a}"),
    ];

    // Act
    let values = values("char-array-join", cases);

    // Assert
    assert_eq!(values, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_keep_trailing_blanks_apart_in_a_varchar_array() {
    // Arrange
    let cases = [
        ("array_position(v, 'bb')", "2"),
        ("array_position(v, 'bb ')", "-"),
        ("array_position(v, vs)", "-"),
        ("'bb' = ANY(v)", "true"),
        ("'bb ' = ANY(v)", "false"),
        ("v @> '{\"bb \"}'", "false"),
        ("v && '{bb}'", "true"),
        ("array_append(v, 'a ')", "{a,bb,\"a \"}"),
    ];

    // Act
    let values = values("varchar-array-search", cases);

    // Assert
    assert_eq!(values, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_filter_rows_by_the_elements_of_a_char_array() {
    // Arrange
    let fixture = chars("char-array-filters");
    let one = vec![vec![Value::Int64(1)]];
    let two = vec![vec![Value::Int64(2)]];

    // Act
    let read = fixture.rows("SELECT id FROM chars WHERE 'a' = ANY(c) AND c @> '{bb}'");
    let derived =
        fixture.rows("SELECT e.id FROM (SELECT id, c AS q FROM chars) e WHERE 'bb' = ANY(e.q)");
    let updated = fixture
        .rows("UPDATE chars SET id = array_position(c, 'bb') WHERE 'a' = ANY(c) RETURNING id");
    let kept = fixture.rows("DELETE FROM chars WHERE NOT c && '{a}' RETURNING id");
    let deleted = fixture.rows("DELETE FROM chars WHERE c && '{a}' RETURNING id");

    // Assert
    assert_eq!(read, one);
    assert_eq!(derived, one);
    assert_eq!(updated, two);
    assert_eq!(kept, Vec::<Vec<Value>>::new());
    assert_eq!(deleted, two);
}
