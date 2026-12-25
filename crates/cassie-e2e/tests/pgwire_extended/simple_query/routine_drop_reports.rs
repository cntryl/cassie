//! The NOTICE PostgreSQL 18.6 sends when `DROP FUNCTION IF EXISTS` or
//! `DROP PROCEDURE IF EXISTS` finds no routine that fits (#2159).

use crate::support_parameter_occurrence_wire::{run_script, Step};
use crate::support_pgwire as wire;

/// The `(SQLSTATE, message)` notices that `sql` gets after `setup`.
fn notices(label: &str, setup: &[&str], sql: &str) -> Vec<(String, String)> {
    let simple = |sql: &str| Step::ThroughReady(vec![wire::simple_query_frame(sql)]);
    let mut steps = setup.iter().map(|sql| simple(sql)).collect::<Vec<_>>();
    steps.push(simple(sql));
    run_script(label, steps)
        .pop()
        .expect("final batch")
        .iter()
        .filter(|(tag, _)| *tag == b'N')
        .map(|(_, payload)| {
            let fields = wire::parse_error_fields(payload);
            let field = |kind: char| {
                fields
                    .iter()
                    .find(|(key, _)| *key == kind)
                    .map_or_default(|(_, value)| value.clone())
            };
            (field('C'), field('M'))
        })
        .collect()
}

fn skipped(message: &str) -> Vec<(String, String)> {
    vec![("00000".to_owned(), message.to_owned())]
}

#[test]
fn should_notice_a_function_that_no_argument_types_fit() {
    // Arrange
    let setup = ["CREATE FUNCTION report_f(x INT) RETURNS INT AS 'x'"];

    // Act
    let other_types = notices(
        "report-drop-function-types",
        &setup,
        "DROP FUNCTION IF EXISTS report_f(text, int)",
    );
    let unknown_name = notices(
        "report-drop-function-name",
        &[],
        "DROP FUNCTION IF EXISTS report_g",
    );

    // Assert
    assert_eq!(
        other_types,
        skipped("function report_f(text, integer) does not exist, skipping")
    );
    assert_eq!(
        unknown_name,
        skipped("function report_g() does not exist, skipping")
    );
}

#[test]
fn should_notice_a_procedure_that_does_not_exist() {
    // Arrange
    let sql = "DROP PROCEDURE IF EXISTS report_p";

    // Act
    let sent = notices("report-drop-procedure", &[], sql);

    // Assert
    assert_eq!(
        sent,
        skipped("procedure report_p() does not exist, skipping")
    );
}

// Control: a function that is dropped gets no notice.
#[test]
fn should_not_notice_a_function_that_is_dropped() {
    // Arrange
    let setup = ["CREATE FUNCTION report_f(x INT) RETURNS INT AS 'x'"];

    // Act
    let sent = notices(
        "report-drop-function-dropped",
        &setup,
        "DROP FUNCTION IF EXISTS report_f",
    );

    // Assert
    assert_eq!(sent, Vec::new());
}
