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
        sql("PREPARE typed(int) AS SELECT $1").completes("PREPARE"),
        sql("EXPLAIN EXECUTE typed(1)").succeeds(),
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
        // The issue allows a refusal, which then fails the transaction.
        sql("DECLARE c BINARY CURSOR FOR SELECT id FROM nov")
            .completes("DECLARE CURSOR")
            .or_fails("0A000"),
        sql("FETCH 1 FROM c")
            .returns(&["\u{0}\u{0}\u{0}\u{1}"])
            .or_fails("25P02"),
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
        r#"CREATE TABLE r (id INT PRIMARY KEY, "firstName" TEXT, "Last" TEXT, plain INT, "a.b" TEXT)"#,
        "INSERT INTO r VALUES (1, 'Ann', 'Lee', 5, 'one.dot'), \
         (2, 'Bob', 'Ray', 6, 'two.dot'), (3, 'Cy', 'Fox', 7, 'three.dot')",
    ]);
    let script = [
        sql("SELECT * FROM r")
            .first_page(2)
            .returns(&["1|Ann|Lee|5|one.dot", "2|Bob|Ray|6|two.dot"]),
        sql("SELECT r.* FROM r")
            .first_page(2)
            .returns(&["1|Ann|Lee|5|one.dot", "2|Bob|Ray|6|two.dot"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2466.
#[test]
fn should_page_case_distinct_spaced_columns_in_each_star_projection_order() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE public.page_rows (\"My Col\" TEXT, \"a.b\" TEXT, n INT, \"N\" TEXT, x INT)",
        "INSERT INTO public.page_rows VALUES ('a', 'one.dot', 1, 'A', 10), \
         ('b', 'two.dot', 2, 'B', 20), ('c', 'three.dot', 3, 'C', 30)",
    ]);
    let script = [
        sql("SELECT t.*, x FROM public.page_rows t ORDER BY t.n")
            .first_page(2)
            .names(&["My Col", "a.b", "n", "N", "x", "x"])
            .returns(&["a|one.dot|1|A|10|10", "b|two.dot|2|B|20|20"]),
        sql("SELECT x, t.* FROM public.page_rows t ORDER BY t.n")
            .first_page(2)
            .names(&["x", "My Col", "a.b", "n", "N", "x"])
            .returns(&["10|a|one.dot|1|A|10", "20|b|two.dot|2|B|20"]),
        sql("SELECT public.page_rows.* FROM public.page_rows ORDER BY n")
            .first_page(2)
            .names(&["My Col", "a.b", "n", "N", "x"])
            .returns(&["a|one.dot|1|A|10", "b|two.dot|2|B|20"]),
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

/// Refs #2466.
#[test]
fn should_page_star_over_names_with_dots_spaces_as_well_as_capitals() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE r (id INT PRIMARY KEY, "a.b" TEXT, "with space" TEXT, n INT, "N" INT)"#,
        "INSERT INTO r VALUES (1, 'dot', 'gap', 5, 50), (2, 'd2', 'g2', 6, 60)",
    ]);
    let script = [
        sql("SELECT * FROM r")
            .first_page(1)
            .returns(&["1|dot|gap|5|50"]),
        sql("SELECT r.* FROM r")
            .first_page(1)
            .returns(&["1|dot|gap|5|50"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2466.
#[test]
fn should_page_a_qualified_star_beside_other_columns() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE t (id INT PRIMARY KEY, "Name" TEXT, x INT)"#,
        "INSERT INTO t VALUES (1, 'Ann', 9), (2, 'Bob', 8)",
    ]);
    let script = [
        sql("SELECT t.*, x FROM t")
            .first_page(1)
            .returns(&["1|Ann|9|9"]),
        sql("SELECT x, t.* FROM t")
            .first_page(1)
            .returns(&["9|1|Ann|9"]),
        sql("SELECT public.t.* FROM t")
            .first_page(1)
            .returns(&["1|Ann|9"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
