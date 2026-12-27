use super::{convert_copy_row, CopyRowOutcome};
use crate::app::bulk_ingest::{CopyColumn, CopyIngestOptions};
use crate::config::CassieRuntimeLimits;
use crate::types::DataType;
use cassie_catalog::FieldMeta;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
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
    convert_with(&columns(), row)
}

fn convert_with(columns: &[CopyColumn], row: Vec<Option<String>>) -> Result<(), CassieError> {
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let options = CopyIngestOptions {
        allow_scalar_enum: false,
        default_marker: None,
        on_error_ignore: false,
        reject_limit: None,
    };
    convert_copy_row(columns, row, 1, options, &controls).map(|outcome| match outcome {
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
    assert_eq!(message, "invalid input syntax for type integer: \"abc\"");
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

fn first_column_failure(data_type: DataType, text: &str) -> (String, String) {
    let row = vec![Some(text.to_owned()), Some("x".to_owned())];
    let error = convert_with(&[column("a", data_type), column("b", DataType::Text)], row)
        .expect_err("rejected value");
    state_and_message(&error)
}

#[test]
fn should_quote_the_value_in_integer_syntax_errors() {
    // Arrange
    let text = "1.5";

    // Act
    let failure = first_column_failure(DataType::Int, text);

    // Assert
    assert_eq!(
        failure,
        (
            "22P02".into(),
            "invalid input syntax for type integer: \"1.5\"".into()
        )
    );
}

#[test]
fn should_quote_the_value_in_bigint_syntax_errors() {
    // Arrange
    let text = "1x";

    // Act
    let failure = first_column_failure(DataType::BigInt, text);

    // Assert
    assert_eq!(
        failure,
        (
            "22P02".into(),
            "invalid input syntax for type bigint: \"1x\"".into()
        )
    );
}

#[test]
fn should_quote_the_value_in_integer_range_errors() {
    // Arrange
    let text = "99999999999";

    // Act
    let failure = first_column_failure(DataType::Int, text);

    // Assert
    assert_eq!(
        failure,
        (
            "22003".into(),
            "value \"99999999999\" is out of range for type integer".into()
        )
    );
}

#[test]
fn should_quote_the_value_in_smallint_range_errors() {
    // Arrange
    let text = "99999";

    // Act
    let failure = first_column_failure(DataType::SmallInt, text);

    // Assert
    assert_eq!(
        failure,
        (
            "22003".into(),
            "value \"99999\" is out of range for type smallint".into()
        )
    );
}

#[test]
fn should_quote_the_value_in_numeric_syntax_errors() {
    // Arrange
    let text = "abc";

    // Act
    let failure = first_column_failure(
        DataType::Extended(crate::types::extended::ExtendedType::Numeric(None)),
        text,
    );

    // Assert
    assert_eq!(
        failure,
        (
            "22P02".into(),
            "invalid input syntax for type numeric: \"abc\"".into()
        )
    );
}

#[test]
fn should_hold_a_skipped_copy_field_until_its_diagnostic_is_dropped() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let text = "x".repeat(64);
    let columns = columns();

    // Act
    let outcome = convert_copy_row(
        &columns,
        vec![Some(text.clone()), Some("follows".into())],
        1,
        CopyIngestOptions {
            allow_scalar_enum: false,
            default_marker: None,
            on_error_ignore: true,
            reject_limit: None,
        },
        &controls,
    )
    .expect("skippable conversion");

    // Assert
    let CopyRowOutcome::Skipped(diagnostic) = outcome else {
        panic!("integer conversion should be rejected");
    };
    assert_eq!(diagnostic.value, text);
    assert!(controls.current_query_memory_bytes() >= text.len());
    drop(diagnostic);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn enum_column() -> CopyColumn {
    use crate::types::{EnumMember, EnumRef, EnumType};
    column(
        "state",
        DataType::Enum(EnumRef::new(EnumType {
            oid: 16_400,
            array_oid: 16_401,
            name: "copy_state".to_owned(),
            qualified_name: "postgres.public.copy_state".to_owned(),
            revision: 1,
            members: vec![EnumMember {
                member_id: 16_402,
                label: "open".to_owned(),
                sort_order: 1.0,
                uncommitted: false,
            }],
        })),
    )
}

const IGNORE_ENUM_ERRORS: CopyIngestOptions<'static> = CopyIngestOptions {
    allow_scalar_enum: true,
    default_marker: None,
    on_error_ignore: true,
    reject_limit: None,
};

/// Refs #2546.
#[test]
fn should_retain_memory_for_the_skipped_enum_label_diagnostic() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let label = "x".repeat(512);
    let fields = [enum_column()];

    // Act
    let outcome = convert_copy_row(
        &fields,
        vec![Some(label.clone())],
        1,
        IGNORE_ENUM_ERRORS,
        &controls,
    )
    .expect("known input error should be skippable");

    // Assert
    let CopyRowOutcome::Skipped(skipped) = outcome else {
        panic!("invalid enum label should be skipped");
    };
    let (state, message) = state_and_message(skipped.error());
    assert_eq!(state, "22P02");
    assert_eq!(
        message,
        format!("invalid input value for enum copy_state: \"{label}\"")
    );
    assert_eq!(skipped.value, label);
    assert!(
        controls.current_query_memory_bytes()
            >= skipped.value.capacity()
                + message.len()
                + cassie_runtime::accounted::json::JSON_MAP_ENTRY_BYTES
                + skipped.column.len(),
        "both owned strings should remain charged"
    );
    drop(skipped);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2546.
#[test]
fn should_release_partial_row_after_enum_input_diagnostic_denial() {
    // Arrange
    let label = "x".repeat(512);
    let fields = [column("a", DataType::Int), enum_column()];
    let row = || vec![Some("1".to_owned()), Some(label.clone())];
    let controls = |budget| {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    };
    let ample = controls(16 * 1024);
    let baseline =
        convert_copy_row(&fields, row(), 1, IGNORE_ENUM_ERRORS, &ample).expect("measure admission");
    drop(baseline);
    let needed = ample.peak_query_memory_bytes();
    let admitted = controls(needed);
    let denied = controls(needed - 1);

    // Act
    let accepted = convert_copy_row(&fields, row(), 1, IGNORE_ENUM_ERRORS, &admitted);
    let refused = convert_copy_row(&fields, row(), 1, IGNORE_ENUM_ERRORS, &denied);

    // Assert
    assert!(matches!(accepted, Ok(CopyRowOutcome::Skipped(_))));
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    assert_eq!(denied.current_query_memory_bytes(), 0);
}

/// Refs #2546.
#[test]
fn should_admit_fail_fast_enum_diagnostic_before_copying_label() {
    // Arrange
    let label = "x".repeat(512);
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: label.len() - 1,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let fields = [enum_column()];

    // Act
    let rejected = convert_copy_row(
        &fields,
        vec![Some(label)],
        1,
        CopyIngestOptions {
            on_error_ignore: false,
            ..IGNORE_ENUM_ERRORS
        },
        &controls,
    );

    // Assert
    assert!(matches!(rejected, Err(CassieError::ResourceLimit(_))));
    assert_eq!(controls.peak_query_memory_bytes(), 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
