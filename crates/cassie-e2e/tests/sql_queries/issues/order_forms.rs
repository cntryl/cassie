//! Open issues about `ORDER BY` and `DISTINCT ON` forms that are not supported
//! yet: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2258.
#[test]
fn should_sort_by_the_position_of_an_unnamed_window_function() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT, c INT)",
        "INSERT INTO p VALUES (1, 10), (2, 20), (3, 30)",
    ]);
    let script = [
        sql("SELECT c, row_number() OVER (ORDER BY c DESC) FROM p ORDER BY 2")
            .returns(&["30|1", "20|2", "10|3"]),
        sql("SELECT c, row_number() OVER (ORDER BY c DESC) FROM p ORDER BY 2 DESC")
            .returns(&["10|3", "20|2", "30|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2307.
#[test]
fn should_accept_a_whole_row_in_distinct_on() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (id INT, k INT)",
        "INSERT INTO s VALUES (1, 2), (1, 2), (2, 1), (NULL, NULL)",
    ]);
    let script = [
        sql("SELECT DISTINCT ON (x) id, k FROM s x ORDER BY x").returns(&[
            "1|2",
            "2|1",
            "NULL|NULL",
        ]),
        sql("SELECT DISTINCT ON (x) id, k FROM s x ORDER BY x DESC").returns(&[
            "NULL|NULL",
            "2|1",
            "1|2",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2310.
#[test]
fn should_keep_the_order_of_a_sorted_query_inside_union_all() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (k INT)",
        "INSERT INTO s VALUES (10), (20), (30)",
    ]);
    let script = [
        sql("(SELECT k FROM s ORDER BY k DESC LIMIT 2) UNION ALL SELECT 1")
            .returns(&["30", "20", "1"]),
        sql(
            "(SELECT k FROM s ORDER BY k DESC LIMIT 2) UNION ALL (SELECT k FROM s ORDER \
             BY k LIMIT 2)",
        )
        .returns(&["30", "20", "10", "20"]),
        sql("SELECT 1 UNION ALL (SELECT k FROM s ORDER BY k DESC)")
            .returns(&["1", "30", "20", "10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2311.
#[test]
fn should_sort_with_using_as_well_as_by_a_generated_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (k INT)",
        "INSERT INTO s VALUES (10), (20), (30)",
    ]);
    let script = [
        sql("SELECT k FROM s ORDER BY k USING >").returns(&["30", "20", "10"]),
        sql("SELECT k FROM s ORDER BY k USING <").returns(&["10", "20", "30"]),
        sql("SELECT k FROM s ORDER BY row_number() OVER (ORDER BY k DESC)")
            .returns(&["30", "20", "10"]),
        sql(r#"SELECT k + 0 FROM s ORDER BY "?column?" DESC"#).returns(&["30", "20", "10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2311.
#[test]
fn should_refuse_a_collation_on_an_output_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (k INT)",
        "INSERT INTO s VALUES (10), (20), (30)",
    ]);
    let script = [sql(r#"SELECT k::text AS a FROM s ORDER BY a COLLATE "C""#).fails("42703")];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
