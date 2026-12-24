//! `||` chooses text, `JSONB` or array concatenation for a bound parameter as
//! `PostgreSQL` does (#2080).

use crate::support_pgwire as wire;
use crate::support_type_metadata_contract::{assert_success, run_cycles};
use cassie::types::Value;

/// A statement, the parameter types its client declares and the bound texts.
type Statement = (
    &'static str,
    &'static [i32],
    &'static [Option<&'static str>],
);

/// The described parameter types, the described result type and the value.
type Answer = (Vec<i32>, i32, Option<String>);

const BESIDE_JSONB: &str = "SELECT '{\"base\":1}'::JSONB || $1";
const BEFORE_JSONB: &str = "SELECT $1 || '{\"base\":1}'::JSONB";

fn setup() -> [(&'static str, Vec<Value>); 2] {
    [
        (
            "CREATE TABLE joined (i INT, j JSONB, t TEXT, n VARCHAR(10), a INT[])",
            vec![],
        ),
        (
            "INSERT INTO joined VALUES (7, '{\"a\":1}', 't', 'n', '{1,2}')",
            vec![],
        ),
    ]
}

/// Describes each statement, then runs it with its values.
fn answers(label: &str, statements: &[Statement]) -> Vec<Answer> {
    let cycles = statements
        .iter()
        .map(|(sql, supplied, values)| {
            let values = values
                .iter()
                .map(|value| value.map(str::as_bytes))
                .collect::<Vec<_>>();
            vec![
                wire::parse_frame_with_types("", sql, supplied),
                wire::describe_statement_frame(""),
                wire::bind_frame_with_formats("", "", &[], &values, &[]),
                wire::execute_frame(""),
                wire::sync_frame(),
            ]
        })
        .collect();
    run_cycles(label, &setup(), cycles)
        .iter()
        .map(|frames| {
            assert_success(frames);
            let parameters = frames
                .iter()
                .find(|(tag, _)| *tag == b't')
                .expect("ParameterDescription");
            let columns = frames
                .iter()
                .find(|(tag, _)| *tag == b'T')
                .expect("RowDescription");
            (
                wire::parse_parameter_description(&parameters.1),
                wire::parse_row_description(&columns.1)[0].type_oid,
                wire::data_rows(frames)[0][0].clone(),
            )
        })
        .collect()
}

fn answer(parameters: &[i32], column: i32, value: &str) -> Answer {
    (parameters.to_vec(), column, Some(value.to_owned()))
}

#[test]
fn should_concatenate_documents_with_a_parameter_beside_jsonb() {
    // Arrange
    let statements: [Statement; 6] = [
        (BESIDE_JSONB, &[0], &[Some("2")]),
        (BEFORE_JSONB, &[0], &[Some("2")]),
        ("SELECT j || $1 FROM joined", &[0], &[Some("2")]),
        (BESIDE_JSONB, &[3802], &[Some("2")]),
        ("SELECT $1 || $2", &[3802, 0], &[Some("2"), Some("3")]),
        (
            "SELECT concat(j || $1, 'x') FROM joined",
            &[0],
            &[Some("2")],
        ),
    ];

    // Act
    let found = answers("issue-2080-jsonb-parameters", &statements);

    // Assert
    assert_eq!(
        found,
        [
            answer(&[3802], 3802, "[{\"base\": 1}, 2]"),
            answer(&[3802], 3802, "[2, {\"base\": 1}]"),
            answer(&[3802], 3802, "[{\"a\": 1}, 2]"),
            answer(&[3802], 3802, "[{\"base\": 1}, 2]"),
            answer(&[3802, 3802], 3802, "[2, 3]"),
            answer(&[3802], 25, "[{\"a\": 1}, 2]x"),
        ]
    );
}

#[test]
fn should_concatenate_text_with_a_text_parameter_beside_jsonb() {
    // Arrange
    let statements: [Statement; 7] = [
        (BESIDE_JSONB, &[25], &[Some("2")]),
        (BEFORE_JSONB, &[25], &[Some("2")]),
        ("SELECT j || $1 FROM joined", &[1043], &[Some("x")]),
        ("SELECT j || $1 FROM joined", &[19], &[Some("x")]),
        ("SELECT t || $1 FROM joined", &[3802], &[Some("2")]),
        ("SELECT $1 || n FROM joined", &[3802], &[Some("2")]),
        ("SELECT $1 || $2", &[25, 3802], &[Some("2"), Some("3")]),
    ];

    // Act
    let found = answers("issue-2080-text-parameters", &statements);

    // Assert
    assert_eq!(
        found,
        [
            answer(&[25], 25, "{\"base\": 1}2"),
            answer(&[25], 25, "2{\"base\": 1}"),
            answer(&[1043], 25, "{\"a\": 1}x"),
            answer(&[19], 25, "{\"a\": 1}x"),
            answer(&[3802], 25, "t2"),
            answer(&[3802], 25, "2n"),
            answer(&[25, 3802], 25, "23"),
        ]
    );
}

#[test]
fn should_concatenate_jsonb_columns_with_text_in_a_parameterized_statement() {
    // Arrange
    let statements: [Statement; 4] = [
        ("SELECT j || t FROM joined WHERE i = $1", &[0], &[Some("7")]),
        (
            "SELECT ''::text || j FROM joined WHERE i = $1",
            &[23],
            &[Some("7")],
        ),
        (
            "SELECT 'u'::name || 1 FROM joined WHERE i = $1",
            &[23],
            &[Some("7")],
        ),
        (
            "SELECT 1 || 'u'::char(1) FROM joined WHERE i = $1",
            &[23],
            &[Some("7")],
        ),
    ];

    // Act
    let found = answers("issue-2080-text-columns", &statements);

    // Assert
    assert_eq!(
        found,
        [
            answer(&[23], 25, "{\"a\": 1}t"),
            answer(&[23], 25, "{\"a\": 1}"),
            answer(&[23], 25, "u1"),
            answer(&[23], 25, "1u"),
        ]
    );
}

#[test]
fn should_extend_an_array_with_a_typed_element_parameter() {
    // Arrange
    let statements: [Statement; 6] = [
        ("SELECT ARRAY[1,2] || $1", &[23], &[Some("3")]),
        ("SELECT $1 || ARRAY[1,2]", &[23], &[Some("3")]),
        ("SELECT a || $1 FROM joined", &[23], &[Some("3")]),
        ("SELECT ARRAY['a'] || $1", &[25], &[Some("b")]),
        ("SELECT $1 || ARRAY[1,2]", &[23], &[None]),
        ("SELECT $1 || a FROM joined", &[0], &[Some("{3}")]),
    ];

    // Act
    let found = answers("issue-2080-array-elements", &statements);

    // Assert
    assert_eq!(
        found,
        [
            answer(&[23], 1007, "{1,2,3}"),
            answer(&[23], 1007, "{3,1,2}"),
            answer(&[23], 1007, "{1,2,3}"),
            answer(&[25], 1009, "{a,b}"),
            answer(&[23], 1007, "{NULL,1,2}"),
            answer(&[1007], 1007, "{3,1,2}"),
        ]
    );
}
