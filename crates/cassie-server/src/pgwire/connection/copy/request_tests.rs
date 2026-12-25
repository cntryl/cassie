use super::{parse_copy_request, split_copy_where};

#[test]
fn should_parse_copy_where_at_the_start_of_the_option_tail() {
    // Arrange
    let sql = "COPY copy_unknown_where FROM STDIN WHERE (\"missing_é\" = 1)";

    // Act
    let request = parse_copy_request(sql)
        .expect("valid COPY")
        .expect("COPY request");

    // Assert
    assert_eq!(request.where_clause.as_deref(), Some("\"missing_é\" = 1"));
}

#[test]
fn should_ignore_quoted_nested_with_non_boundary_where_text() {
    // Arrange
    let options = "WITH (FORMAT CSV, NULL ' WHERE ', FORCE_NULL (\"where\")) WHERE (id = 1)";
    let no_boundary = "WHEREVER id = 1";
    let no_space = "WHERE(id = 1)";

    // Act
    let (prefix, predicate) = split_copy_where(options);

    // Assert
    assert_eq!(
        prefix,
        "WITH (FORMAT CSV, NULL ' WHERE ', FORCE_NULL (\"where\"))"
    );
    assert_eq!(predicate.as_deref(), Some("id = 1"));
    assert_eq!(split_copy_where(no_boundary), (no_boundary, None));
    assert_eq!(split_copy_where(no_space), (no_space, None));
}

#[test]
fn should_keep_a_missing_copy_target_on_the_existing_error_path() {
    // Arrange
    let sql = "COPY FROM STDIN";

    // Act
    let error = parse_copy_request(sql).expect_err("missing target");

    // Assert
    assert!(matches!(
        error,
        cassie_runtime::CassieError::Parse(message)
            if message == "COPY requires FROM STDIN or TO STDOUT"
    ));
}

#[test]
fn should_accept_option_list_without_with_keyword() {
    // Arrange
    let sql = "COPY t FROM STDIN (DELIMITER '|')";

    // Act
    let request = parse_copy_request(sql)
        .expect("valid COPY")
        .expect("COPY request");

    // Assert
    assert_eq!(request.delimiter, Some('|'));
}

#[test]
fn should_default_option_list_format_to_text() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (DELIMITER '|')";

    // Act
    let request = parse_copy_request(sql)
        .expect("valid COPY")
        .expect("COPY request");

    // Assert
    assert_eq!(request.format, super::CopyWireFormat::Text);
}

#[test]
fn should_default_escape_to_the_quote_character() {
    // Arrange
    let sql = "COPY t FROM STDIN WITH (FORMAT CSV, QUOTE '''')";

    // Act
    let request = parse_copy_request(sql)
        .expect("valid COPY")
        .expect("COPY request");

    // Assert
    assert_eq!((request.quote, request.escape), ('\'', '\''));
}

#[test]
fn should_require_stdout_for_copy_to_and_stdin_for_copy_from() {
    // Arrange
    let malformed = [
        ("COPY t TO STDIN", "COPY TO requires STDOUT"),
        ("COPY t FROM STDOUT", "COPY FROM requires STDIN"),
    ];

    // Act
    let errors = malformed.map(|(sql, _)| parse_copy_request(sql).expect_err("malformed COPY"));

    // Assert
    for (error, (_, expected)) in errors.into_iter().zip(malformed) {
        assert!(
            matches!(error, cassie_runtime::CassieError::Parse(message) if message == expected)
        );
    }
}
