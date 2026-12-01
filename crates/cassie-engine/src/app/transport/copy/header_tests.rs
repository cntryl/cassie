use super::validate_header;
use crate::app::bulk_ingest::CopyColumn;
use crate::app::transport::copy::CopyHeaderMode;
use crate::app::transport::copy::CopyOperationError;
use crate::catalog::FieldMeta;
use crate::types::DataType;

fn columns() -> Vec<CopyColumn> {
    ["a", "b"]
        .iter()
        .map(|name| {
            CopyColumn::Field(FieldMeta {
                name: (*name).to_owned(),
                data_type: DataType::Text,
                domain: None,
                is_indexed: false,
                boost: None,
            })
        })
        .collect()
}

fn header(names: &[Option<&str>]) -> Vec<Vec<Option<String>>> {
    vec![names.iter().map(|name| name.map(str::to_owned)).collect()]
}

fn message(rows: &[Vec<Option<String>>]) -> String {
    let error = validate_header(&columns(), CopyHeaderMode::Match, rows).expect_err("rejected");
    match error {
        CopyOperationError::Cassie(error) => error.descriptor().message,
        other => panic!("unexpected COPY error variant: {}", variant_name(&other)),
    }
}

fn variant_name(error: &CopyOperationError) -> &'static str {
    match error {
        CopyOperationError::Cassie(_) => "Cassie",
        CopyOperationError::Undefined(..) => "Undefined",
        CopyOperationError::Jsonb(_) => "Jsonb",
    }
}

#[test]
fn should_accept_a_header_naming_the_target_columns_in_order() {
    // Arrange
    let rows = header(&[Some("a"), Some("b")]);

    // Act
    let result = validate_header(&columns(), CopyHeaderMode::Match, &rows);

    // Assert
    assert!(result.is_ok());
}

#[test]
fn should_report_header_with_too_few_fields() {
    // Arrange
    let rows = header(&[Some("a")]);

    // Act
    let text = message(&rows);

    // Assert
    assert!(text.contains("wrong number of fields in header line: got 1, expected 2"));
}

#[test]
fn should_report_first_mismatching_header_field() {
    // Arrange
    let rows = header(&[Some("x"), Some("y")]);

    // Act
    let text = message(&rows);

    // Assert
    assert!(text.contains("column name mismatch in header line field 1: got \"x\", expected \"a\""));
}

#[test]
fn should_report_null_header_field_as_null() {
    // Arrange
    let rows = header(&[Some("a"), None]);

    // Act
    let text = message(&rows);

    // Assert
    assert!(text.contains("column name mismatch in header line field 2: got null, expected \"b\""));
}
