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
fn should_accept_copy_to_stdin_as_well_as_from_stdout() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql("COPY t TO STDIN").returns(&["1\t1", "2\t2"]),
        sql("COPY t FROM STDOUT")
            .copy_input("3\t3\n")
            .completes("COPY 1"),
        sql("SELECT id, a FROM t ORDER BY id").returns(&["1|1", "2|2", "3|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2472.
#[test]
fn should_write_the_header_with_a_delimiter_as_well_as_a_column_list() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE h (id INT PRIMARY KEY, t TEXT, "Mixed Case" INT)"#,
        "INSERT INTO h VALUES (1, 'a', NULL), (2, 'b', 3)",
    ]);
    let script = [
        sql("COPY h TO STDOUT WITH (HEADER, DELIMITER '|')").returns(&[
            "id|t|Mixed Case",
            "1|a|\\N",
            "2|b|3",
        ]),
        sql(r#"COPY h ("Mixed Case", id) TO STDOUT WITH (HEADER)"#).returns(&[
            "Mixed Case\tid",
            "\\N\t1",
            "3\t2",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2540.
#[test]
fn should_load_three_dimensions_as_well_as_quoted_elements_as_well_as_refuse_a_ragged_array() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE ar (id INT PRIMARY KEY, v INT[], w TEXT[], n NUMERIC[])"]);
    let script = [
        sql("COPY ar (id, v) FROM STDIN")
            .copy_input("1\t{{1,2},{3}}\n")
            .fails("22P02"),
        sql("COPY ar (id, v) FROM STDIN")
            .copy_input("2\t{{{1,NULL},{3,4}},{{5,6},{7,8}}}\n")
            .completes("COPY 1"),
        sql("COPY ar (id, w, n) FROM STDIN WITH (FORMAT csv)")
            .copy_input("3,\"{{a,NULL},{\"\"b,c\"\",d}}\",\"{{1.50,2},{NULL,4}}\"\n")
            .completes("COPY 1"),
        sql("SELECT id, v, w, n FROM ar ORDER BY id").returns(&[
            "2|{{{1,NULL},{3,4}},{{5,6},{7,8}}}|NULL|NULL",
            r#"3|NULL|{{a,NULL},{"b,c",d}}|{{1.50,2},{NULL,4}}"#,
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2873.
#[test]
fn should_run_copy_with_keywords_next_to_a_parenthesis() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (a INT, b TEXT)"]);
    let script = [
        sql("COPY t(a, b)FROM STDIN(FORMAT csv)")
            .copy_input("1,it's\n")
            .completes("COPY 1"),
        sql("COPY(SELECT a, b FROM t)TO STDOUT WITH(FORMAT csv)").returns(&["1,it's"]),
        sql(r"COPY (SELECT E'a\'b', $$it's$$) TO STDOUT").returns(&["a'b\tit's"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
