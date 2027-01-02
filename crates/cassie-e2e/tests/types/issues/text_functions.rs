//! Open issues about number formatting and text functions: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2496.
#[test]
fn should_format_numbers_with_to_char() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT to_char(1234.5, 'FM9,999.00')").returns(&["1,234.50"]),
        sql("SELECT to_char(5, '000')").returns(&[" 005"]),
        sql("SELECT to_char(-5, '000')").returns(&["-005"]),
        sql("SELECT to_char(1234567::bigint, 'FM9G999G999')").returns(&["1,234,567"]),
        sql("SELECT to_char(1.5::float8, 'FM990D00')").returns(&["1.50"]),
        sql("SELECT to_char(-12.3, 'S99.9')").returns(&["-12.3"]),
        sql("SELECT to_char(12, '99999')").returns(&["    12"]),
        sql("SELECT to_char(-12.5, 'FM99.0MI')").returns(&["12.5-"]),
        sql("SELECT to_char(-12, '99PR')").returns(&["<12>"]),
        sql("SELECT to_char(123456, '999')").returns(&[" ###"]),
        sql("SELECT to_char(0.5, '9.99')").returns(&["  .50"]),
        sql("SELECT to_char(5::smallint, 'FM009')").returns(&["005"]),
        sql("SELECT to_char(1234, 'FM$9999')").returns(&["$1234"]),
        sql("SELECT to_char(1234.5, '9,999.99')").returns(&[" 1,234.50"]),
        sql("SELECT to_char(-1234.5, '9G999D9')").returns(&["-1,234.5"]),
        sql("SELECT to_char(42::bigint, 'S9999')").returns(&["  +42"]),
        sql("SELECT to_char(3.25::real, 'FM90.00')").returns(&["3.25"]),
        sql("SELECT to_char(-0.1::float8, 'FM0.00')").returns(&["-0.10"]),
        sql("SELECT to_char(0, '999')").returns(&["   0"]),
        sql("SELECT to_char(12, 'MI999')").returns(&["  12"]),
        sql("SELECT to_char(NULL::int, '99')").returns(&["NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2766.
#[test]
fn should_keep_the_results_of_text_functions_whose_memory_is_counted() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT split_part('a,b,c', ',', 2)").returns(&["b"]),
        sql("SELECT strpos('abcabc', 'ca')").returns(&["3"]),
        sql("SELECT position('ca' IN 'abcabc')").returns(&["3"]),
        sql("SELECT lower('ΟΔΟΣ')").returns(&["οδος"]),
        sql("SELECT upper('straße')").returns(&["STRASSE"]),
        sql("SELECT concat('a', NULL, 1, true)").returns(&["a1t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2496.
#[test]
fn should_format_a_number_column_with_to_char() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ty (id INT PRIMARY KEY, n INT)",
        "INSERT INTO ty VALUES (1, 5)",
    ]);
    let script = [sql("SELECT to_char(n, '000') FROM ty").returns(&[" 005"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2497.
#[test]
fn should_quote_a_value_with_quote_literal() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT quote_literal('a'), quote_literal(E'it''s'), quote_literal(42)")
            .returns(&["'a'|'it''s'|'42'"]),
        sql(r"SELECT quote_literal(E'a\\b'), quote_literal(NULL::text)")
            .returns(&[r"E'a\\b'|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2497.
#[test]
fn should_split_text_into_rows_with_string_to_table() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT string_to_table('a,b', ',')")
            .names(&["string_to_table"])
            .returns(&["a", "b"]),
        sql("SELECT x FROM string_to_table('a,b,,c', ',') x").returns(&["a", "b", "", "c"]),
        sql("SELECT x FROM string_to_table('a,b,,c', ',', '') x").returns(&["a", "b", "NULL", "c"]),
        sql("SELECT x FROM string_to_table('abc', NULL) x").returns(&["a", "b", "c"]),
        sql("SELECT count(*) FROM string_to_table(NULL, ',') x").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2497.
#[test]
fn should_fold_the_case_as_well_as_decode_the_escapes_of_a_text() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT casefold('AbC'), casefold(NULL)").returns(&["abc|NULL"]),
        sql(r"SELECT unistr('d\0061t\+000061'), unistr(NULL)").returns(&["data|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2497.
#[test]
fn should_write_an_array_as_json_with_array_to_json() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT array_to_json(ARRAY[1,2]), array_to_json(ARRAY[[1,2],[3,4]])")
            .returns(&["[1,2]|[[1,2],[3,4]]"]),
        sql("SELECT array_to_json(ARRAY['a',NULL]), array_to_json(NULL::int[])")
            .returns(&[r#"["a",null]|NULL"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2497. The answers are those of `PostgreSQL` 19.
#[test]
fn should_refuse_what_the_text_functions_cannot_read() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(r"SELECT unistr('\d83d\de00'), unistr('a\\b')").returns(&[r"😀|a\b"]),
        sql(r"SELECT unistr('\d83d')").fails("42601"),
        sql(r"SELECT unistr('\zz')").fails("42601"),
        sql(r"SELECT convert_from('\xff', 'UTF8')").fails("22021"),
        sql(r"SELECT convert_from('\xe4', 'LATIN1')").returns(&["ä"]),
        sql(r"SELECT convert_from('\x41', 'nope')").fails("22023"),
        sql("SELECT to_hex(-1::bigint), to_hex(NULL::int)").returns(&["ffffffffffffffff|NULL"]),
        sql("SELECT x FROM regexp_split_to_table('a1b22c', '[0-9]+') x").returns(&["a", "b", "c"]),
        sql("SELECT x, n FROM string_to_table('a,b', ',') WITH ORDINALITY AS t(x, n)")
            .returns(&["a|1", "b|2"]),
        // Cassie does not write exponents.
        sql("SELECT to_char(5, '9.9EEEE')").fails("0A000"),
        sql("SELECT to_char(5, 'SMI9')").fails("42601"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
