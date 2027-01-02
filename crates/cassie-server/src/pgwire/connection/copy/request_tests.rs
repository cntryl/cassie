use super::{parse_copy_request, split_copy_where, CopyTarget};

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

/// Refs #2597. `PostgreSQL` takes either standard stream name in each direction.
#[test]
fn should_accept_stdin_as_well_as_stdout_in_both_copy_directions() {
    // Arrange
    let statements = ["COPY t TO STDIN", "COPY t FROM STDOUT"];

    // Act
    let accepted = statements.map(|sql| matches!(parse_copy_request(sql), Ok(Some(_))));

    // Assert
    assert_eq!(accepted, [true, true], "{statements:?}");
}

/// Refs #2873.
#[test]
fn should_accept_copy_keywords_next_to_a_parenthesis() {
    // Arrange
    let statements = [
        "COPY t TO STDOUT WITH(FORMAT csv)",
        "COPY t FROM STDIN(FORMAT csv)",
        "COPY(SELECT 1) TO STDOUT",
        "COPY(SELECT 1)TO STDOUT",
        "COPY t(a)FROM STDIN",
        "COPY t FROM STDIN WHERE(a = 1)",
        "COPY t FROM STDIN WITH (FORMAT csv)WHERE a = 1",
    ];

    // Act
    let parsed = statements.map(|sql| {
        let request = parse_copy_request(sql).ok().flatten()?;
        Some((request.target, request.where_clause))
    });

    // Assert
    let table = |columns: &[&str], target_sql: &str| CopyTarget::Table {
        relation: "t".to_owned(),
        columns: columns.iter().map(|&column| column.to_owned()).collect(),
        target_sql: target_sql.to_owned(),
    };
    let query = || CopyTarget::Query("SELECT 1".to_owned());
    let condition = Some("a = 1".to_owned());
    assert_eq!(
        parsed,
        [
            Some((table(&[], "t"), None)),
            Some((table(&[], "t"), None)),
            Some((query(), None)),
            Some((query(), None)),
            Some((table(&["a"], "t(a)"), None)),
            Some((table(&[], "t"), condition.clone())),
            Some((table(&[], "t"), condition)),
        ]
    );
}

/// Refs #2873.
#[test]
fn should_scan_escape_and_dollar_quoted_literals_in_copy() {
    // Arrange
    let quotes = [
        "COPY t TO STDOUT WITH (FORMAT csv, QUOTE E'\\'')",
        "COPY t TO STDOUT WITH (FORMAT csv, QUOTE $$'$$)",
        "COPY t TO STDOUT CSV QUOTE E'\\''",
    ];
    let queries = [
        r"SELECT E'a\'b'",
        "SELECT $$it's$$",
        "SELECT $q$) TO STDOUT ($q$",
        r#"SELECT E'\') TO ' AS "a""b""#,
    ];

    // Act
    let quote_values = quotes.map(|sql| {
        let request = parse_copy_request(sql).ok().flatten()?;
        Some(request.quote)
    });
    let targets = queries.map(|query| {
        let request = parse_copy_request(&format!("COPY ({query}) TO STDOUT"));
        Some(request.ok().flatten()?.target)
    });

    // Assert
    assert_eq!(quote_values, [Some('\''); 3]);
    assert_eq!(
        targets,
        queries.map(|query| Some(CopyTarget::Query(query.to_owned())))
    );
}
