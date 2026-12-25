//! `||` appends a `JSONB` element to a `JSONB[]` and joins `TEXT` with
//! `VARCHAR` arrays (#2231). The expected values are from `PostgreSQL` 18.6.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn joined(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE j (id INT PRIMARY KEY, ja JSONB[], j JSONB, tx TEXT[], \
             vc VARCHAR(5), va VARCHAR(5)[], t TEXT)",
            "INSERT INTO j VALUES (1, ARRAY['{\"a\":1}'::jsonb], '2', ARRAY['p'], 'q', \
             ARRAY['v'], 't')",
            "INSERT INTO j VALUES (2, ARRAY['1'::jsonb, NULL], NULL, ARRAY['p', NULL], \
             NULL, NULL, NULL)",
        ],
    )
}

/// Each row of `SELECT` over the expressions, as the joined elements of each.
fn elements(fixture: &SqlFixture, expressions: &[&str]) -> Vec<Vec<Value>> {
    let columns = expressions
        .iter()
        .map(|expression| format!("array_to_string({expression}, ';', 'N')"))
        .collect::<Vec<_>>()
        .join(", ");
    fixture.rows(&format!("SELECT {columns} FROM j ORDER BY id"))
}

fn texts(values: &[&str]) -> Vec<Value> {
    values
        .iter()
        .map(|value| Value::String((*value).to_owned()))
        .collect()
}

#[test]
fn should_join_character_arrays_with_elements() {
    // Arrange
    let fixture = joined("issue-2231-strings");

    // Act
    let rows = elements(
        &fixture,
        &[
            "tx || vc", "vc || tx", "va || t", "t || va", "va || tx", "tx || va",
        ],
    );

    // Assert
    assert_eq!(
        rows,
        [
            texts(&["p;q", "q;p", "v;t", "t;v", "v;p", "p;v"]),
            texts(&["p;N;N", "N;p;N", "N", "N", "p;N", "p;N"]),
        ]
    );
}

#[test]
fn should_append_a_document_to_a_jsonb_array() {
    // Arrange
    let fixture = joined("issue-2231-documents");

    // Act
    let rows = elements(
        &fixture,
        &[
            "ja || j",
            "j || ja",
            "ja || NULL::jsonb",
            "ja || '[3]'::jsonb",
        ],
    );

    // Assert
    assert_eq!(
        rows,
        [
            texts(&[
                "{\"a\": 1};2",
                "2;{\"a\": 1}",
                "{\"a\": 1};N",
                "{\"a\": 1};[3]",
            ]),
            texts(&["1;N;N", "N;1;N", "1;N;N", "1;N;[3]"]),
        ]
    );
}

#[test]
fn should_append_to_the_column_that_is_updated() {
    // Arrange
    let fixture = joined("issue-2231-update");

    // Act
    for sql in [
        "UPDATE j SET ja = ja || j, tx = tx || vc, va = va || t",
        "UPDATE j SET ja = j || ja, tx = vc || tx",
    ] {
        fixture.execute(sql).expect("setup");
    }
    let rows = elements(&fixture, &["ja", "tx", "va"]);

    // Assert
    assert_eq!(
        rows,
        [
            texts(&["2;{\"a\": 1};2", "q;p;q", "v;t"]),
            texts(&["N;1;N;N", "N;p;N;N", "N"]),
        ]
    );
}

#[test]
fn should_refuse_a_json_document_beside_a_jsonb_array() {
    // Arrange
    let fixture = joined("issue-2231-json");

    // Act
    let refused = fixture.error("SELECT ja || '1'::json FROM j").to_string();

    // Assert
    assert!(refused.contains("does not exist"), "{refused}");
}

#[test]
fn should_widen_integer_arrays_when_appending_integer_elements() {
    // Arrange
    let fixture = sql_fixture("issue-2261-integer-array-concat", &[]);

    // Act
    let result = fixture.rows(
        "SELECT (ARRAY[1,2] || 3::bigint)::text, \
                pg_typeof(ARRAY[1,2] || 3::bigint)::text, \
                (ARRAY[1,2] || 3::smallint)::text, \
                (3::bigint || ARRAY[1,2])::text, \
                (ARRAY[1,2] || ARRAY[3::bigint])::text",
    );

    // Assert
    assert_eq!(
        result,
        vec![vec![
            Value::String("{1,2,3}".to_owned()),
            Value::String("bigint[]".to_owned()),
            Value::String("{1,2,3}".to_owned()),
            Value::String("{3,1,2}".to_owned()),
            Value::String("{1,2,3}".to_owned()),
        ]]
    );
}
