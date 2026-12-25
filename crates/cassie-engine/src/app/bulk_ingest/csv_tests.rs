use super::parse_csv_payload;

#[test]
fn should_parse_copy_csv_quoted_newlines() {
    // Arrange
    let payload = b"row-1,\"first line\nsecond line\"\n";

    // Act
    let rows = parse_csv_payload(payload).expect("quoted newline");

    // Assert
    assert_eq!(
        rows,
        vec![vec![
            Some("row-1".to_string()),
            Some("first line\nsecond line".to_string())
        ]]
    );
}

#[test]
fn should_parse_copy_csv_escaped_quotes() {
    // Arrange
    let payload = b"row-1,\"a \"\"quoted\"\" value\"\n";

    // Act
    let rows = parse_csv_payload(payload).expect("escaped quotes");

    // Assert
    assert_eq!(rows[0][1], Some("a \"quoted\" value".to_string()));
}

#[test]
fn should_treat_quoted_copy_null_marker_as_literal() {
    // Arrange
    let payload = b"row-1,\\N,\"\\N\"\n";

    // Act
    let rows = parse_csv_payload(payload).expect("null markers");

    // Assert
    assert_eq!(
        rows[0],
        vec![Some("row-1".to_string()), None, Some("\\N".to_string())]
    );
}

#[test]
fn should_parse_unquoted_empty_csv_fields_as_null_in_every_position() {
    // Arrange
    let payload = b",\"\",\r\n\"q\",,";

    // Act
    let rows = parse_csv_payload(payload).expect("empty fields");

    // Assert
    assert_eq!(
        rows,
        vec![
            vec![None, Some(String::new()), None],
            vec![Some("q".to_string()), None, None],
        ]
    );
}
