//! PostgreSQL string-function error SQLSTATEs for #803 and #1735.

use crate::support_parameter_occurrence_wire::{run_script, Step};
use crate::support_pgwire as wire;

#[test]
fn should_reject_overlay_bounds_outside_int4_range() {
    // Arrange
    let batches = run_script(
        "overlay-int4-overflow-sqlstate-recovery",
        vec![
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT overlay('x' PLACING 'y' FROM 2147483646 FOR 1), \
                 overlay('x' PLACING 'y' FROM 2147483645 FOR 2)",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT overlay('x' PLACING 'y' FROM 2147483647 FOR 1)",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame("SELECT 1 AS recovery")]),
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT overlay('x' PLACING 'y' FROM 2 FOR 2147483647)",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame("SELECT 1 AS recovery")]),
        ],
    );

    // Act
    let boundary_controls = &batches[0];
    let from_overflow = &batches[1];
    let from_recovery = &batches[2];
    let for_overflow = &batches[3];
    let for_recovery = &batches[4];

    // Assert
    assert_eq!(wire::error_code(boundary_controls), None);
    assert_eq!(
        wire::data_rows(boundary_controls),
        vec![vec![Some("xy".to_owned()), Some("xy".to_owned())]]
    );
    assert_eq!(wire::error_code(from_overflow).as_deref(), Some("22003"));
    assert_eq!(
        wire::data_rows(from_overflow),
        Vec::<Vec<Option<String>>>::new()
    );
    assert_eq!(wire::error_code(from_recovery), None);
    assert_eq!(
        wire::data_rows(from_recovery),
        vec![vec![Some("1".to_owned())]]
    );
    assert_eq!(wire::error_code(for_overflow).as_deref(), Some("22003"));
    assert_eq!(
        wire::data_rows(for_overflow),
        Vec::<Vec<Option<String>>>::new()
    );
    assert_eq!(wire::error_code(for_recovery), None);
    assert_eq!(
        wire::data_rows(for_recovery),
        vec![vec![Some("1".to_owned())]]
    );
}

#[test]
fn should_return_22023_given_a_zero_field_position_when_split_part_is_called() {
    // Arrange
    let batches = run_script(
        "split-part-zero-position-sqlstate",
        vec![
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT split_part('a,b', ',', 1) AS field",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT split_part('a,b', ',', 0) AS field",
            )]),
        ],
    );

    // Act
    let valid_control = &batches[0];
    let zero_position = &batches[1];

    // Assert
    assert_eq!(wire::error_code(valid_control), None);
    assert_eq!(
        wire::data_rows(valid_control),
        vec![vec![Some("a".to_owned())]]
    );
    assert_eq!(
        wire::error_code(zero_position).as_deref(),
        Some("22023"),
        "split_part zero-position ErrorResponse: {:?}",
        zero_position
            .iter()
            .filter(|frame| frame.0 == b'E')
            .map(|frame| wire::parse_error_fields(&frame.1))
            .collect::<Vec<_>>()
    );
    let fields = wire::parse_error_fields(
        &zero_position
            .iter()
            .find(|frame| frame.0 == b'E')
            .expect("split_part zero-position ErrorResponse")
            .1,
    );
    assert!(fields
        .iter()
        .any(|(kind, value)| { *kind == 'M' && value == "field position must not be zero" }));
}

#[test]
fn should_return_22004_given_a_null_identifier_when_identifier_formatting_is_requested() {
    // Arrange
    let batches = run_script(
        "format-null-identifier-sqlstate",
        vec![
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT format('%I', 'field') AS identifier",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT format('%I', NULL::TEXT) AS identifier",
            )]),
        ],
    );

    // Act
    let valid_control = &batches[0];
    let null_identifier = &batches[1];

    // Assert
    assert_eq!(wire::error_code(valid_control), None);
    assert_eq!(
        wire::data_rows(valid_control),
        vec![vec![Some("field".to_owned())]]
    );
    assert_eq!(
        wire::error_code(null_identifier).as_deref(),
        Some("22004"),
        "format NULL-identifier ErrorResponse: {:?}",
        null_identifier
            .iter()
            .filter(|frame| frame.0 == b'E')
            .map(|frame| wire::parse_error_fields(&frame.1))
            .collect::<Vec<_>>()
    );
    let fields = wire::parse_error_fields(
        &null_identifier
            .iter()
            .find(|frame| frame.0 == b'E')
            .expect("format NULL-identifier ErrorResponse")
            .1,
    );
    assert!(fields.iter().any(|(kind, value)| {
        *kind == 'M' && value == "null values cannot be formatted as an SQL identifier"
    }));
}
