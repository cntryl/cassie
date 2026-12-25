//! Open issues about copy: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2472.
#[test]
fn should_write_the_header_line_in_text_format() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE h  (id INT PRIMARY KEY, t TEXT)",
        "CREATE TABLE h2 (id INT PRIMARY KEY, t TEXT)",
        "INSERT INTO h VALUES (1, 'a'), (2, 'b')",
    ]);
    let statement = sql("COPY h TO STDOUT WITH (HEADER)").returns(&["id\tt", "1\ta", "2\tb"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2540.
#[test]
fn should_load_arrays_with_more_than_one_dimension() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE ar (id INT PRIMARY KEY, v INT[], w TEXT[], n NUMERIC[])"]);
    let script = [
        sql("COPY ar (id, v) FROM STDIN")
            .copy_input("2\t{{1,2},{3,4}}\n")
            .completes("COPY 1"),
        sql("COPY ar (id, w) FROM STDIN")
            .copy_input("3\t{{a,b},{c,d}}\n")
            .completes("COPY 1"),
        sql("COPY ar (id, n) FROM STDIN")
            .copy_input("4\t{{1.5,2},{3,4}}\n")
            .completes("COPY 1"),
        sql("COPY ar (id, v) FROM STDIN WITH (FORMAT csv)")
            .copy_input("5,\"{{1,2},{3,4}}\"\n")
            .completes("COPY 1"),
        sql("COPY ar (id, v) FROM STDIN")
            .copy_input("6\t{{1,NULL},{3,4}}\n")
            .completes("COPY 1"),
        sql("SELECT id, v, w, n FROM ar ORDER BY id").returns(&[
            "2|{{1,2},{3,4}}|NULL|NULL",
            "3|NULL|{{a,b},{c,d}}|NULL",
            "4|NULL|NULL|{{1.5,2},{3,4}}",
            "5|{{1,2},{3,4}}|NULL|NULL",
            "6|{{1,NULL},{3,4}}|NULL|NULL",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2597.
#[test]
fn should_refuse_copy_to_stdin() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, a INT)"]);
    let statement = sql("COPY t TO STDIN").fails("42601");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
