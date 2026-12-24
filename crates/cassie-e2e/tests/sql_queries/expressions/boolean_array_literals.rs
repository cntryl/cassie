//! A boolean that is compared with the elements of an array literal (#2260).

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn flags(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE flags (id INT, v BOOLEAN, many BOOLEAN[])",
            "INSERT INTO flags VALUES (1, TRUE, '{t,f}'), (2, FALSE, '{f}')",
        ],
    )
}

fn ids(values: &[i64]) -> Vec<Vec<Value>> {
    values.iter().map(|id| vec![Value::Int64(*id)]).collect()
}

fn filtered(fixture: &SqlFixture, filter: &str) -> Vec<Vec<Value>> {
    fixture.rows(&format!("SELECT id FROM flags WHERE {filter} ORDER BY id"))
}

#[test]
fn should_match_a_boolean_against_the_elements_of_an_array_literal() {
    // Arrange
    let fixture = flags("boolean-any-literal");
    let cases: [(&str, &[i64]); 11] = [
        ("v = ANY ('{t}')", &[1]),
        ("v = ANY ('{true}')", &[1]),
        ("v = SOME ('{yes,on}')", &[1]),
        ("v <> ANY ('{t}')", &[2]),
        ("v = ALL ('{t}')", &[1]),
        ("v <> ALL ('{t}')", &[2]),
        ("v = ANY ('{f,NULL}')", &[2]),
        ("NOT (v = ANY ('{t}'))", &[2]),
        ("v > ANY ('{f}')", &[1]),
        ("(id = 1) = ANY ('{t}')", &[1]),
        ("coalesce(v, FALSE) = ANY ('{t}')", &[1]),
    ];

    // Act
    let found = cases.map(|(filter, _)| filtered(&fixture, filter));

    // Assert
    for ((filter, expected), rows) in cases.iter().zip(&found) {
        assert_eq!(rows, &ids(expected), "{filter}");
    }
}

#[test]
fn should_answer_a_boolean_array_comparison_in_every_part_of_a_query() {
    // Arrange
    let fixture = flags("boolean-any-nested");

    // Act
    let values = fixture.rows("SELECT v = ANY ('{t}') FROM flags ORDER BY id");
    let common_table = fixture.rows(
        "WITH c AS (SELECT id, v FROM flags), \
         d AS (SELECT id FROM c WHERE v = ANY ('{t}')) SELECT id FROM d",
    );
    let derived =
        fixture.rows("SELECT id FROM (SELECT id, v AS w FROM flags) s WHERE w = ANY ('{t}')");

    // Assert
    assert_eq!(
        values,
        vec![vec![Value::Bool(true)], vec![Value::Bool(false)]]
    );
    assert_eq!(common_table, ids(&[1]));
    assert_eq!(derived, ids(&[1]));
}

#[test]
fn should_change_only_the_rows_that_a_boolean_array_literal_matches() {
    // Arrange
    let fixture = flags("boolean-any-writes");

    // Act
    let updated = fixture.execute("UPDATE flags SET id = id + 10 WHERE v = ANY ('{t}')");
    let after_update = fixture.rows("SELECT id FROM flags ORDER BY id");
    let deleted = fixture.execute("DELETE FROM flags WHERE v = ALL ('{f}')");
    let after_delete = fixture.rows("SELECT id FROM flags ORDER BY id");

    // Assert
    updated.expect("update by a boolean array literal");
    deleted.expect("delete by a boolean array literal");
    assert_eq!(after_update, ids(&[2, 11]));
    assert_eq!(after_delete, ids(&[11]));
}

#[test]
fn should_read_a_string_beside_a_boolean_array_as_a_boolean() {
    // Arrange
    let fixture = flags("boolean-any-string");
    let cases: [(&str, &[i64]); 3] = [
        ("'t' = ANY (many)", &[1]),
        ("'off' = ALL (many)", &[2]),
        ("'1' = ANY (ARRAY[v])", &[1]),
    ];

    // Act
    let found = cases.map(|(filter, _)| filtered(&fixture, filter));

    // Assert
    for ((filter, expected), rows) in cases.iter().zip(&found) {
        assert_eq!(rows, &ids(expected), "{filter}");
    }
}

#[test]
fn should_refuse_text_that_is_no_boolean_beside_a_boolean() {
    // Arrange
    let fixture = flags("boolean-any-invalid");
    let statements = [
        "SELECT id FROM flags WHERE v = ANY ('{maybe}')",
        "SELECT id FROM flags WHERE 'maybe' = ANY (many)",
    ];

    // Act
    let results = statements.map(|sql| fixture.execute(sql));

    // Assert
    for (sql, result) in statements.iter().zip(&results) {
        assert!(
            matches!(result, Err(error) if error.to_string().contains("maybe")),
            "{sql}: {result:?}"
        );
    }
}

#[test]
fn should_keep_matching_a_boolean_against_a_typed_array() {
    // Arrange
    let fixture = flags("boolean-any-typed");

    // Act
    let cast = filtered(&fixture, "v = ANY ('{t}'::boolean[])");
    let constructed = filtered(&fixture, "v = ANY (ARRAY[TRUE])");
    let parameter = fixture.cassie.execute_sql(
        &fixture.session,
        "SELECT id FROM flags WHERE v = ANY ($1)",
        vec![Value::String("{t}".to_string())],
    );

    // Assert
    assert_eq!(cast, ids(&[1]));
    assert_eq!(constructed, ids(&[1]));
    let parameter = parameter.expect("an array parameter that is sent as text");
    assert_eq!(parameter.rows(), ids(&[1]));
}
