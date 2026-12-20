use super::parse_csv_payload;
use crate::app::CopyCsvOptions;
use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryExecutionControls;
use std::time::Instant;

fn options<'a>() -> CopyCsvOptions<'a> {
    CopyCsvOptions {
        delimiter: ',',
        quote: '"',
        escape: '"',
        null_marker: "",
        force_null: &[],
        force_not_null: &[],
    }
}

#[test]
fn should_admit_csv_quoted_null_empty_with_newline_fields() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let payload = b",\"\",\"a\n\"\"b\"\r\nx,y,z";
    // Act
    let (rows, memory) = parse_csv_payload(payload, options(), true, &controls).expect("CSV");
    // Assert
    assert_eq!(
        rows,
        vec![
            vec![None, Some(String::new()), Some("a\n\"b".into())],
            vec![Some("x".into()), Some("y".into()), Some("z".into())]
        ]
    );
    assert!(controls.current_query_memory_bytes() > 0);
    drop((rows, memory));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reject_csv_decoder_growth_before_exceeding_budget() {
    // Arrange
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: 1,
        ..CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    // Act
    let decoded = parse_csv_payload(b"a,b\n", options(), true, &controls);
    // Assert
    assert!(decoded.is_err());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_preserve_embedded_empty_unquoted_null_policy() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let options = CopyCsvOptions {
        null_marker: "\\N",
        ..options()
    };
    // Act
    let (rows, memory) = parse_csv_payload(b",\"\",\\N\n", options, true, &controls).expect("CSV");
    // Assert
    assert_eq!(rows, vec![vec![None, Some(String::new()), None]]);
    drop((rows, memory));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_preserve_unicode_force_null_with_not_null_controls() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let options = CopyCsvOptions {
        null_marker: "ø",
        force_null: &[0],
        force_not_null: &[1],
        ..options()
    };
    // Act
    let (rows, memory) = parse_csv_payload(
        "\"ø\",ø,\"a\r\nb\"\r\n".as_bytes(),
        options,
        false,
        &controls,
    )
    .expect("CSV");
    // Assert
    assert_eq!(
        rows,
        vec![vec![None, Some("ø".into()), Some("a\r\nb".into())]]
    );
    drop((rows, memory));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_keep_backslash_dot_line_as_csv_data() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let payload = b"a\n\\.\nc\n";
    // Act
    let (rows, _memory) = parse_csv_payload(payload, options(), true, &controls).expect("CSV");
    // Assert
    assert_eq!(
        rows,
        vec![
            vec![Some("a".into())],
            vec![Some("\\.".into())],
            vec![Some("c".into())]
        ]
    );
}

#[test]
fn should_decode_escape_character_before_escape_character_in_quoted_csv() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let custom = CopyCsvOptions {
        escape: '\\',
        ..options()
    };
    let payload = b"\"a\\\\b\\\"c\"\n";
    // Act
    let (rows, _memory) = parse_csv_payload(payload, custom, true, &controls).expect("CSV");
    // Assert
    assert_eq!(rows, vec![vec![Some("a\\b\"c".into())]]);
}

fn parse_rows(payload: &[u8]) -> Result<Vec<Vec<Option<String>>>, String> {
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    parse_csv_payload(payload, options(), true, &controls)
        .map(|(rows, _memory)| rows)
        .map_err(|error| error.descriptor().message)
}

fn pair(left: &str, right: &str) -> Vec<Option<String>> {
    vec![Some(left.into()), Some(right.into())]
}

#[test]
fn should_reject_crlf_record_after_lf_records_in_csv() {
    // Arrange
    let payload = b"1,x\n2,y\r\n";

    // Act
    let message = parse_rows(payload).expect_err("mixed endings");

    // Assert
    assert_eq!(message, "unquoted carriage return found in data");
}

#[test]
fn should_reject_lf_record_after_crlf_records_in_csv() {
    // Arrange
    let payload = b"1,x\r\n2,y\n";

    // Act
    let message = parse_rows(payload).expect_err("mixed endings");

    // Assert
    assert_eq!(message, "unquoted newline found in data");
}

#[test]
fn should_reject_unterminated_carriage_return_after_lf_record_in_csv() {
    // Arrange
    let payload = b"1,x\n2,y\r";

    // Act
    let message = parse_rows(payload).expect_err("mixed endings");

    // Assert
    assert_eq!(message, "unquoted carriage return found in data");
}

#[test]
fn should_split_csv_records_on_bare_carriage_returns_when_first_record_ends_that_way() {
    // Arrange
    let payload = b"1,x\r2,y\r";

    // Act
    let rows = parse_rows(payload).expect("bare CR records");

    // Assert
    assert_eq!(rows, vec![pair("1", "x"), pair("2", "y")]);
}

#[test]
fn should_reject_newline_after_bare_carriage_return_record_in_csv() {
    // Arrange
    let payload = b"1,x\r2,y\n";

    // Act
    let message = parse_rows(payload).expect_err("mixed endings");

    // Assert
    assert_eq!(message, "unquoted newline found in data");
}

#[test]
fn should_accept_mixed_line_endings_inside_quoted_csv_fields() {
    // Arrange
    let payload = b"1,\"a\nb\"\r\n2,\"c\rd\"\r\n";

    // Act
    let rows = parse_rows(payload).expect("quoted endings");

    // Assert
    assert_eq!(rows, vec![pair("1", "a\nb"), pair("2", "c\rd")]);
}

#[test]
fn should_accept_unterminated_final_csv_record_after_crlf_records() {
    // Arrange
    let payload = b"1,x\r\n2,y";

    // Act
    let rows = parse_rows(payload).expect("unterminated tail");

    // Assert
    assert_eq!(rows, vec![pair("1", "x"), pair("2", "y")]);
}

#[test]
fn should_report_unterminated_quoted_field_with_the_postgresql_message() {
    // Arrange
    let payload = b"1,\"abc\n";

    // Act
    let message = parse_rows(payload).expect_err("unterminated quote");

    // Assert
    assert_eq!(message, "unterminated CSV quoted field");
}
