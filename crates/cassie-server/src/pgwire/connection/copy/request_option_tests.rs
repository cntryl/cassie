use super::{parse_copy_request, ColumnSelection, CopyHeader, CopyRequest, CopyWireFormat};

fn request(sql: &str) -> CopyRequest {
    parse_copy_request(sql)
        .expect("valid COPY")
        .expect("COPY request")
}

fn rejection(sql: &str) -> (String, String) {
    let error = parse_copy_request(sql).expect_err("rejected COPY");
    let descriptor = error.descriptor();
    (descriptor.sql_state.to_string(), descriptor.message)
}

fn columns(names: &[&str]) -> ColumnSelection {
    ColumnSelection::Columns(names.iter().map(|name| (*name).to_owned()).collect())
}

#[test]
fn should_accept_legacy_csv_header_keywords() {
    // Arrange
    let sql = "COPY t FROM STDIN CSV HEADER";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(
        (parsed.format, parsed.header),
        (CopyWireFormat::Csv, CopyHeader::Skip)
    );
}

#[test]
fn should_accept_legacy_options_after_with() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH CSV HEADER";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(
        (parsed.format, parsed.header),
        (CopyWireFormat::Csv, CopyHeader::Skip)
    );
}

#[test]
fn should_accept_legacy_binary_keyword() {
    // Arrange
    let sql = "COPY t FROM STDIN BINARY";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.format, CopyWireFormat::Binary);
}

#[test]
fn should_accept_legacy_delimiter_with_optional_as() {
    // Arrange
    let sql = "COPY t FROM STDIN DELIMITER AS ';'";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.delimiter, Some(';'));
}

#[test]
fn should_accept_legacy_null_string_without_as() {
    // Arrange
    let sql = "COPY t FROM STDIN NULL 'NN'";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.null_marker.as_deref(), Some("NN"));
}

#[test]
fn should_accept_legacy_quote_with_escape_characters() {
    // Arrange
    let sql = "COPY t FROM STDIN CSV QUOTE AS '|' ESCAPE '\\'";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!((parsed.quote, parsed.escape), ('|', '\\'));
}

#[test]
fn should_accept_legacy_force_not_null_column_list() {
    // Arrange
    let sql = "COPY t FROM STDIN CSV FORCE NOT NULL a, b";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.force_not_null, columns(&["a", "b"]));
}

#[test]
fn should_accept_legacy_force_null_star() {
    // Arrange
    let sql = "COPY t FROM STDIN CSV FORCE NULL *";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.force_null, ColumnSelection::All);
}

#[test]
fn should_accept_several_legacy_options_in_sequence() {
    // Arrange
    let sql = "COPY t FROM STDIN CSV HEADER DELIMITER ';' NULL 'N'";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(
        (parsed.delimiter, parsed.null_marker.as_deref()),
        (Some(';'), Some("N"))
    );
}

#[test]
fn should_reject_legacy_keyword_after_a_parenthesized_option_list() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv) HEADER";

    // Act
    let (state, _message) = rejection(sql);

    // Assert
    assert_eq!(state, "42601");
}

#[test]
fn should_reject_legacy_keyword_after_a_second_with() {
    // Arrange
    let sql = "COPY t FROM STDIN CSV WITH HEADER";

    // Act
    let (state, _message) = rejection(sql);

    // Assert
    assert_eq!(state, "42601");
}

#[test]
fn should_reject_parenthesized_legacy_force_column_list() {
    // Arrange
    let sql = "COPY t FROM STDIN CSV FORCE NOT NULL (b)";

    // Act
    let (state, _message) = rejection(sql);

    // Assert
    assert_eq!(state, "42601");
}

#[test]
fn should_reject_repeated_legacy_keyword_as_conflicting() {
    // Arrange
    let sql = "COPY t FROM STDIN CSV CSV";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        ("42601".into(), "conflicting or redundant options".into())
    );
}

#[test]
fn should_reject_legacy_force_quote_for_copy_from() {
    // Arrange
    let sql = "COPY t FROM STDIN CSV FORCE QUOTE b";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "0A000".into(),
            "COPY FORCE_QUOTE cannot be used with COPY FROM".into()
        )
    );
}

#[test]
fn should_reject_multi_character_delimiter_as_unsupported() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER '||')";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "0A000".into(),
            "COPY delimiter must be a single one-byte character".into()
        )
    );
}

#[test]
fn should_reject_empty_delimiter_as_unsupported() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER '')";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "0A000".into(),
            "COPY delimiter must be a single one-byte character".into()
        )
    );
}

#[test]
fn should_reject_multibyte_delimiter_as_unsupported() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER 'é')";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "0A000".into(),
            "COPY delimiter must be a single one-byte character".into()
        )
    );
}

#[test]
fn should_reject_multi_character_quote_as_unsupported() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv, QUOTE '||')";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "0A000".into(),
            "COPY quote must be a single one-byte character".into()
        )
    );
}

#[test]
fn should_reject_empty_escape_as_unsupported() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv, ESCAPE '')";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "0A000".into(),
            "COPY escape must be a single one-byte character".into()
        )
    );
}

#[test]
fn should_reject_repeated_parenthesized_option_as_conflicting() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER ',', DELIMITER ';')";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        ("42601".into(), "conflicting or redundant options".into())
    );
}

#[test]
fn should_reject_quote_option_outside_csv_mode() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (QUOTE '\"')";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        ("0A000".into(), "COPY QUOTE requires CSV mode".into())
    );
}

#[test]
fn should_reject_delimiter_that_equals_the_csv_quote() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv, DELIMITER '\"')";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "22023".into(),
            "COPY delimiter and quote must be different".into()
        )
    );
}

#[test]
fn should_reject_delimiter_inside_the_null_specification() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER ',', NULL ',')";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "22023".into(),
            "COPY delimiter character must not appear in the NULL specification".into()
        )
    );
}

#[test]
fn should_reject_binary_mode_delimiter_with_the_postgresql_message() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT binary, DELIMITER ',')";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "42601".into(),
            "cannot specify DELIMITER in BINARY mode".into()
        )
    );
}

#[test]
fn should_reject_unrecognized_option_with_the_postgresql_message() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (BOGUS)";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        ("42601".into(), "option \"bogus\" not recognized".into())
    );
}

#[test]
fn should_reject_unrecognized_format_with_the_postgresql_message() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT bogus)";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "22023".into(),
            "COPY format \"bogus\" not recognized".into()
        )
    );
}

#[test]
fn should_accept_bare_header_in_a_parenthesized_text_option_list() {
    // Arrange
    let sql = "COPY t FROM STDIN (HEADER)";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(
        (parsed.format, parsed.header),
        (CopyWireFormat::Text, CopyHeader::Skip)
    );
}

#[test]
fn should_accept_header_true_with_explicit_text_format() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT text, HEADER true)";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(
        (parsed.format, parsed.header),
        (CopyWireFormat::Text, CopyHeader::Skip)
    );
}

#[test]
fn should_accept_header_match_with_text_format() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT text, HEADER match)";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(
        (parsed.format, parsed.header),
        (CopyWireFormat::Text, CopyHeader::Match)
    );
}

#[test]
fn should_accept_legacy_header_without_csv() {
    // Arrange
    let sql = "COPY t FROM STDIN HEADER";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(
        (parsed.format, parsed.header),
        (CopyWireFormat::Text, CopyHeader::Skip)
    );
}

#[test]
fn should_reject_invalid_header_value_with_the_postgresql_message() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv, HEADER bogus)";

    // Act
    let failure = rejection(sql);

    // Assert
    assert_eq!(
        failure,
        (
            "42601".into(),
            "header requires a Boolean value or \"match\"".into()
        )
    );
}
