use super::{convert_copy_row, CopyRowOutcome};
use crate::app::bulk_ingest::{CopyColumn, CopyIngestOptions};
use crate::app::CassieError;
use crate::catalog::FieldMeta;
use crate::config::CassieRuntimeLimits;
use crate::runtime::QueryExecutionControls;
use crate::types::DataType;
use std::time::Instant;

fn column(name: &str, data_type: DataType) -> CopyColumn {
    CopyColumn::Field(FieldMeta {
        name: name.to_owned(),
        data_type,
        domain: None,
        is_indexed: false,
        boost: None,
    })
}

fn columns() -> Vec<CopyColumn> {
    vec![column("a", DataType::Int), column("b", DataType::Text)]
}

fn convert(row: Vec<Option<String>>) -> Result<(), CassieError> {
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let options = CopyIngestOptions {
        default_marker: None,
        on_error_ignore: false,
        reject_limit: None,
    };
    let columns = columns();
    convert_copy_row(&columns, row, 1, options, &controls).map(|outcome| match outcome {
        CopyRowOutcome::Accepted(_) | CopyRowOutcome::Skipped(_) => (),
    })
}

fn state_and_message(error: &CassieError) -> (String, String) {
    let descriptor = error.descriptor();
    (descriptor.sql_state.to_string(), descriptor.message)
}

#[test]
fn should_report_unparsable_field_before_a_missing_column() {
    // Arrange
    let row = vec![Some("abc".to_owned())];

    // Act
    let error = convert(row).expect_err("invalid integer");

    // Assert
    let (state, message) = state_and_message(&error);
    assert_eq!(state, "22P02");
    assert!(message.contains("invalid input syntax for type integer"));
}

#[test]
fn should_name_the_first_missing_column_after_converting_present_fields() {
    // Arrange
    let row = vec![Some("1".to_owned())];

    // Act
    let error = convert(row).expect_err("missing column");

    // Assert
    let (state, message) = state_and_message(&error);
    assert_eq!(state, "22P04");
    assert!(message.contains("missing data for column \"b\""));
}

#[test]
fn should_report_extra_data_before_converting_any_field() {
    // Arrange
    let row = vec![
        Some("abc".to_owned()),
        Some("x".to_owned()),
        Some("y".to_owned()),
    ];

    // Act
    let error = convert(row).expect_err("extra data");

    // Assert
    let (state, message) = state_and_message(&error);
    assert_eq!(state, "22P04");
    assert!(message.contains("extra data after last expected column"));
}
