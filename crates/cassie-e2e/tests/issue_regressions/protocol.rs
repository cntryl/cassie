//! Open issues about protocol: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2250.
#[test]
fn should_explain_a_cursor_or_prepared_statement() {
    // Arrange
    let mut database = Database::with(&["PREPARE q AS SELECT 1"]);
    let script = [
        sql("EXPLAIN EXECUTE q").succeeds(),
        sql("EXPLAIN DECLARE c CURSOR FOR SELECT 1").succeeds(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2282.
#[test]
fn should_return_binary_values_from_a_binary_cursor() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE nov (id INT)", "INSERT INTO nov VALUES (1)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("DECLARE c BINARY CURSOR FOR SELECT id FROM nov").completes("DECLARE CURSOR"),
        sql("FETCH 1 FROM c").returns(&["\u{0}\u{0}\u{0}\u{1}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2466.
#[test]
fn should_return_the_values_of_star_with_a_fetch_size() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE r (id INT PRIMARY KEY, "firstName" TEXT, "Last" TEXT, plain INT)"#,
        "INSERT INTO r VALUES (1, 'Ann', 'Lee', 5), (2, 'Bob', 'Ray', 6), (3, 'Cy', 'Fox', 7)",
    ]);
    let script = [
        sql("SELECT * FROM r")
            .first_page(2)
            .returns(&["1|Ann|Lee|5", "2|Bob|Ray|6"]),
        sql("SELECT r.* FROM r")
            .first_page(2)
            .returns(&["1|Ann|Lee|5", "2|Bob|Ray|6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2478.
#[test]
fn should_answer_small_protocol_cases_as_postgresql_does() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE r (id INT, n INT)",
        "CREATE TABLE cq (id INT, t TEXT)",
    ]);
    let script = [
        sql("SELEC 1").fails("42601"),
        sql("COPY r (id,id) FROM STDIN")
            .copy_input("1\t2\n")
            .fails("42701"),
        sql("COPY cq (id,t) FROM STDIN WITH (DEFAULT 'D')")
            .copy_input("1\tD\n")
            .fails("22P04"),
        sql("SELECT count(*) FROM cq").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
