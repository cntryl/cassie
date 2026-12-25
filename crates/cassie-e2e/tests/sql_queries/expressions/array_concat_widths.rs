//! `||` joins arrays and elements of different number types into an array of the
//! wider type (#2261, `PostgreSQL` 18.6).

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn widths(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE widths (i INT[], b BIGINT[], f FLOAT[], x BIGINT, y SMALLINT)",
            "INSERT INTO widths VALUES ('{1,2}', '{1,2}', '{1.5}', 3, 3)",
        ],
    )
}

/// The array that `expression` gives and its type.
fn joined(fixture: &SqlFixture, expression: &str, from: &str) -> Vec<Value> {
    let sql =
        format!("SELECT CAST({expression} AS TEXT), CAST(pg_typeof({expression}) AS TEXT){from}");
    fixture.rows(&sql).swap_remove(0)
}

fn answer(array: &str, type_name: &str) -> Vec<Value> {
    vec![
        Value::String(array.to_owned()),
        Value::String(type_name.to_owned()),
    ]
}

#[test]
fn should_join_an_integer_array_to_another_integer_width() {
    // Arrange
    let fixture = widths("issue-2261-constants");
    let cases = [
        ("ARRAY[1,2] || 3::bigint", "{1,2,3}", "bigint[]"),
        ("ARRAY[1,2] || 3::smallint", "{1,2,3}", "integer[]"),
        ("3::bigint || ARRAY[1,2]", "{3,1,2}", "bigint[]"),
        ("3::smallint || ARRAY[1,2]", "{3,1,2}", "integer[]"),
        ("ARRAY[1,2] || ARRAY[3::bigint]", "{1,2,3}", "bigint[]"),
        (
            "ARRAY[1,2] || 3::bigint || ARRAY[4]",
            "{1,2,3,4}",
            "bigint[]",
        ),
        ("ARRAY[1,2] || 9999999999", "{1,2,9999999999}", "bigint[]"),
    ];

    // Act
    let answers = cases.map(|(expression, _, _)| joined(&fixture, expression, ""));

    // Assert
    for ((expression, array, type_name), found) in cases.into_iter().zip(answers) {
        assert_eq!(found, answer(array, type_name), "{expression}");
    }
}

#[test]
fn should_join_array_columns_to_columns_of_another_number_type() {
    // Arrange
    let fixture = widths("issue-2261-columns");
    let cases = [
        ("i || x", "{1,2,3}", "bigint[]"),
        ("x || i", "{3,1,2}", "bigint[]"),
        ("b || y", "{1,2,3}", "bigint[]"),
        ("i || y", "{1,2,3}", "integer[]"),
        ("i || b", "{1,2,1,2}", "bigint[]"),
        ("i || 2.5::float", "{1,2,2.5}", "double precision[]"),
        ("i || f", "{1,2,1.5}", "double precision[]"),
    ];

    // Act
    let answers = cases.map(|(expression, _, _)| joined(&fixture, expression, " FROM widths"));
    let updated = fixture.rows("UPDATE widths SET i = i || x RETURNING CAST(i AS TEXT)");

    // Assert
    for ((expression, array, type_name), found) in cases.into_iter().zip(answers) {
        assert_eq!(found, answer(array, type_name), "{expression}");
    }
    assert_eq!(updated, vec![vec![Value::String("{1,2,3}".to_owned())]]);
}
