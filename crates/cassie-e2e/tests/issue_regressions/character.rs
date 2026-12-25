//! Open issues about character: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2172.
#[test]
fn should_pad_char_values() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE c (x CHAR(5))", "INSERT INTO c VALUES ('ab')"]);
    let script = [
        sql("SELECT '[' || x || ']', x, octet_length(x) FROM c").returns(&["[ab]|ab   |5"]),
        sql("INSERT INTO c VALUES ('é')").completes("INSERT 0 1"),
        sql("SELECT x, octet_length(x), length(x), x::text FROM c WHERE x = 'é'")
            .returns(&["é    |6|1|é"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2197.
#[test]
fn should_trim_spaces_of_a_value_in_a_varchar_array() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE va (a VARCHAR(3)[])"]);
    let script = [
        sql("INSERT INTO va VALUES (ARRAY['abc  '])").completes("INSERT 0 1"),
        sql("SELECT a FROM va").returns(&["{abc}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2246.
#[test]
fn should_drop_the_padding_of_a_cast_to_char_in_concatenation() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT 'x'::char(2) || 'y'").returns(&["xy"]),
        sql("SELECT a || '|' FROM (SELECT 'x'::char(2) AS a) q").returns(&["x|"]),
        sql("SELECT 'x '::text || 'y'::char(3)").returns(&["x y"]),
        sql("SELECT 'x'::char(2) || 'y'::char(2)").returns(&["xy"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2479.
#[test]
fn should_find_a_value_in_a_char_array() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ca (id INT, c CHAR(3), a CHAR(3)[])",
        "INSERT INTO ca VALUES (1, 'a', '{a,b}')",
    ]);
    let script = [
        sql("SELECT id FROM ca WHERE 'a' = ANY(a)").returns(&["1"]),
        sql("SELECT id FROM ca WHERE c = ANY(a)").returns(&["1"]),
        sql("SELECT id FROM ca WHERE 'a' <> ALL(a)").returns_nothing(),
        sql("SELECT array_position(a, 'b') FROM ca").returns(&["2"]),
        sql("SELECT array_position(a, c) FROM ca").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2610.
#[test]
fn should_drop_the_padding_of_a_char_value_stored_as_text() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, s TEXT, v VARCHAR(9))"]);
    let script = [
        sql("INSERT INTO t (id, s) SELECT 20, 'ab'::char(4)").completes("INSERT 0 1"),
        sql("INSERT INTO t (id, v) SELECT 21, 'ab'::char(4)").completes("INSERT 0 1"),
        sql("INSERT INTO t (id, s, v) VALUES (22, 'ab'::char(4), 'ab'::char(4))")
            .completes("INSERT 0 1"),
        sql("INSERT INTO t (id) VALUES (23)").completes("INSERT 0 1"),
        sql("UPDATE t SET s = 'ab'::char(4), v = 'ab'::char(4) WHERE id = 23")
            .completes("UPDATE 1"),
        sql("SELECT id, length(s), length(v), s = 'ab' FROM t ORDER BY id").returns(&[
            "20|2|NULL|t",
            "21|NULL|2|NULL",
            "22|2|2|t",
            "23|2|2|t",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
