use super::{parse_copy_request, CopyHeader, CopyOnError, CopyRequest, CopyWireFormat};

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

fn failure(state: &str, message: &str) -> (String, String) {
    (state.to_owned(), message.to_owned())
}

#[test]
fn should_require_on_error_ignore_for_reject_limit() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (REJECT_LIMIT 5)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure(
            "22023",
            "COPY REJECT_LIMIT requires ON_ERROR to be set to IGNORE"
        )
    );
}

#[test]
fn should_reject_zero_reject_limit() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (ON_ERROR ignore, REJECT_LIMIT 0)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure("22023", "REJECT_LIMIT (0) must be greater than zero")
    );
}

#[test]
fn should_accept_quoted_reject_limit() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (ON_ERROR ignore, REJECT_LIMIT '5')";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.reject_limit, Some(5));
}

#[test]
fn should_reject_an_empty_option_list() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH ()";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(result, failure("42601", "syntax error at or near \")\""));
}

#[test]
fn should_reject_a_trailing_comma_in_the_option_list() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv,)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(result, failure("42601", "syntax error at or near \")\""));
}

#[test]
fn should_reject_a_leading_comma_in_the_option_list() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (,)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(result, failure("42601", "syntax error at or near \",\""));
}

#[test]
fn should_accept_quoted_header_on() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (HEADER 'on')";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.header, CopyHeader::Skip);
}

#[test]
fn should_accept_quoted_header_match() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (HEADER 'match')";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.header, CopyHeader::Match);
}

#[test]
fn should_accept_numeric_header_one() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (HEADER 1)";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.header, CopyHeader::Skip);
}

#[test]
fn should_accept_quoted_header_off() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (HEADER 'off')";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.header, CopyHeader::None);
}

#[test]
fn should_reject_numeric_header_two() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (HEADER 2)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure("42601", "header requires a Boolean value or \"match\"")
    );
}

#[test]
fn should_reject_quoted_header_abbreviation() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (HEADER 't')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure("42601", "header requires a Boolean value or \"match\"")
    );
}

#[test]
fn should_accept_on_error_stop() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (ON_ERROR stop)";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.on_error, CopyOnError::Stop);
}

#[test]
fn should_accept_quoted_on_error_ignore() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (ON_ERROR 'ignore')";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.on_error, CopyOnError::Ignore);
}

#[test]
fn should_reject_unknown_on_error_value() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (ON_ERROR bogus)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure("22023", "COPY ON_ERROR \"bogus\" not recognized")
    );
}

#[test]
fn should_flag_freeze_outside_a_fresh_table_for_execution() {
    // Arrange
    let sql = "COPY t FROM STDIN FREEZE";

    // Act
    let parsed = request(sql);

    // Assert
    assert!(parsed.freeze);
}

#[test]
fn should_flag_parenthesized_freeze_for_execution() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FREEZE)";

    // Act
    let parsed = request(sql);

    // Assert
    assert!(parsed.freeze);
}

#[test]
fn should_flag_freeze_true_for_execution() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FREEZE 'on')";

    // Act
    let parsed = request(sql);

    // Assert
    assert!(parsed.freeze);
}

#[test]
fn should_accept_freeze_false_as_a_no_op() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FREEZE false)";

    // Act
    let parsed = request(sql);

    // Assert
    assert!(!parsed.freeze);
}

#[test]
fn should_reject_non_boolean_freeze_value() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FREEZE bogus)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(result, failure("42601", "freeze requires a Boolean value"));
}

#[test]
fn should_accept_escape_string_tab_delimiter() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER E'\\t')";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.delimiter, Some('\t'));
}

#[test]
fn should_accept_legacy_escape_string_delimiter() {
    // Arrange
    let sql = "COPY t FROM STDIN CSV DELIMITER E'\\t'";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.delimiter, Some('\t'));
}

#[test]
fn should_reject_text_delimiter_that_is_a_period() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER '.')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(result, failure("22023", "COPY delimiter cannot be \".\""));
}

#[test]
fn should_reject_text_delimiter_that_is_a_lowercase_letter() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER 'a', NULL 'a')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(result, failure("22023", "COPY delimiter cannot be \"a\""));
}

#[test]
fn should_reject_text_delimiter_that_is_a_backslash() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER '\\', NULL '\\')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(result, failure("22023", "COPY delimiter cannot be \"\\\""));
}

#[test]
fn should_accept_csv_delimiter_that_is_a_period() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv, DELIMITER '.')";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.delimiter, Some('.'));
}

#[test]
fn should_reject_csv_delimiter_repeated_in_the_null_string() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv, DELIMITER '\\', NULL '\\')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure(
            "22023",
            "COPY delimiter character must not appear in the NULL specification"
        )
    );
}

#[test]
fn should_reject_newline_delimiter() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER E'\\n')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure(
            "22023",
            "COPY delimiter cannot be newline or carriage return"
        )
    );
}

#[test]
fn should_reject_null_string_with_a_newline() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (NULL E'a\\nb')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure(
            "22023",
            "COPY null representation cannot use newline or carriage return"
        )
    );
}

#[test]
fn should_reject_quoted_uppercase_format_name() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT 'CSV')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure("22023", "COPY format \"CSV\" not recognized")
    );
}

#[test]
fn should_accept_quoted_identifier_format_name() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT \"csv\")";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.format, CopyWireFormat::Csv);
}

#[test]
fn should_fold_unquoted_format_name_to_lowercase() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT CSV)";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.format, CopyWireFormat::Csv);
}

#[test]
fn should_reject_csv_quote_inside_the_default_string() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv, DEFAULT '\"')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure(
            "0A000",
            "CSV quote character must not appear in the DEFAULT specification"
        )
    );
}

#[test]
fn should_reject_delimiter_inside_the_default_string() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv, DEFAULT ',')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure(
            "0A000",
            "COPY delimiter character must not appear in the DEFAULT specification"
        )
    );
}

#[test]
fn should_reject_default_string_equal_to_the_null_string() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (NULL 'x', DEFAULT 'x')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure(
            "0A000",
            "NULL specification and DEFAULT specification cannot be the same"
        )
    );
}

#[test]
fn should_reject_unknown_log_verbosity() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (LOG_VERBOSITY bogus)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure("22023", "COPY LOG_VERBOSITY \"bogus\" not recognized")
    );
}

#[test]
fn should_accept_silent_log_verbosity() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (LOG_VERBOSITY silent)";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.format, CopyWireFormat::Text);
}

#[test]
fn should_name_the_trailing_keyword_after_a_parenthesized_option_list() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT csv) HEADER";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure("42601", "syntax error at or near \"HEADER\"")
    );
}

#[test]
fn should_restrict_binary_mode_to_on_error_stop() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT binary, ON_ERROR ignore)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure("42601", "only ON_ERROR STOP is allowed in BINARY mode")
    );
}

#[test]
fn should_reject_freeze_for_copy_to() {
    // Arrange
    let sql = "COPY t TO STDOUT FREEZE";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure("22023", "COPY FREEZE cannot be used with COPY TO")
    );
}

#[test]
fn should_reject_default_string_for_copy_to() {
    // Arrange
    let sql = "COPY t TO STDOUT WITH (DEFAULT 'x')";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(
        result,
        failure("0A000", "COPY DEFAULT cannot be used with COPY TO")
    );
}

#[test]
fn should_report_missing_delimiter_parameter_like_postgresql() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(result, failure("42601", "delimiter requires a parameter"));
}

#[test]
fn should_report_missing_format_parameter_like_postgresql() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT)";

    // Act
    let result = rejection(sql);

    // Assert
    assert_eq!(result, failure("42601", "format requires a parameter"));
}

#[test]
fn should_accept_a_numeric_null_string() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (NULL 5)";

    // Act
    let parsed = request(sql);

    // Assert
    assert_eq!(parsed.null_marker.as_deref(), Some("5"));
}
