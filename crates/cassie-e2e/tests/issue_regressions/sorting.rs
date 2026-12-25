//! Open issues about sorting: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2212.
#[test]
fn should_refuse_sort_expressions_that_distinct_or_union_cannot_use() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE b (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE c (id INT PRIMARY KEY, w INT)",
    ]);
    let script = [
        sql("SELECT DISTINCT v AS w FROM b ORDER BY v + 0").fails("42P10"),
        sql("SELECT v FROM b UNION SELECT w FROM c ORDER BY v + 1").fails("0A000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2271.
#[test]
fn should_sort_a_set_operation_by_a_name_that_both_joined_tables_have() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s1 (k INT, v INT)",
        "CREATE TABLE s2 (k INT, w INT)",
        "INSERT INTO s1 VALUES (2, 1), (1, 2)",
        "INSERT INTO s2 VALUES (1, 3), (2, 4)",
    ]);
    let statement = sql("SELECT s1.k FROM s1 JOIN s2 ON s1.k = s2.k UNION SELECT 9 ORDER BY k")
        .returns(&["1", "2", "9"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2306.
#[test]
fn should_sort_by_an_output_name_that_equal_expressions_share() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (id INT, k INT)",
        "INSERT INTO s VALUES (1, 3), (2, 4)",
    ]);
    let script = [
        sql("SELECT max(k) AS a, max(k) AS a FROM s GROUP BY id ORDER BY a DESC")
            .returns(&["4|4", "3|3"]),
        sql("SELECT k AS a, k AS a FROM s UNION ALL SELECT 5, 6 ORDER BY a DESC").fails("42702"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2430.
#[test]
fn should_sort_by_an_output_that_is_an_element_of_its_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE oa (id INT, d INT[])",
        "INSERT INTO oa VALUES (1, ARRAY[1, 9]), (2, ARRAY[2, 5]), (3, ARRAY[3, 7])",
    ]);
    let statement = sql("SELECT id, d[2] FROM oa ORDER BY d").returns(&["2|5", "3|7", "1|9"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2462.
#[test]
fn should_sort_by_a_column_of_a_quoted_table_beside_an_equal_output() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "M" ("N" INT, x TEXT, id INT PRIMARY KEY)"#,
        r#"INSERT INTO "M" VALUES (10, 'x1', 1), (20, 'x0', 2)"#,
    ]);
    let script = [
        sql(r#"SELECT id::text, x FROM "M" ORDER BY "M".id LIMIT 1"#).returns(&["1|x1"]),
        sql(r#"SELECT x AS id, "N" FROM "M" ORDER BY "M".id"#).returns(&["x1|10", "x0|20"]),
        sql(r#"SELECT x AS "N" FROM "M" ORDER BY "M"."N""#).returns(&["x1", "x0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2620.
#[test]
fn should_sort_by_the_alias_of_a_window_function_in_a_join() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE orders (id INT PRIMARY KEY, total INT)",
        "INSERT INTO orders VALUES (1, 10), (2, 20)",
        "CREATE TABLE refunds (id INT PRIMARY KEY, total INT)",
        "INSERT INTO refunds VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql(
            "SELECT o.id, sum(o.total) OVER (PARTITION BY o.id) AS total FROM orders o JOIN \
             refunds r ON r.id = o.id ORDER BY total DESC",
        )
        .returns(&["2|20", "1|10"]),
        sql(
            "SELECT o.id, sum(o.total) OVER (PARTITION BY o.id) AS total FROM orders o JOIN \
             refunds r ON r.id = o.id ORDER BY 2 DESC",
        )
        .returns(&["2|20", "1|10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2624.
#[test]
fn should_sort_by_an_alias_that_column_lists_hide() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 5), (2, 6)",
        "CREATE TABLE u (uid INT PRIMARY KEY, m INT)",
        "INSERT INTO u VALUES (1, 30), (2, 20)",
    ]);
    let script = [
        sql(
            "SELECT a.x AS k FROM (SELECT id AS k FROM t) a(x) JOIN (SELECT uid AS k FROM u) \
             b(y) ON a.x = b.y ORDER BY 1",
        )
        .returns(&["1", "2"]),
        sql(
            "SELECT b.y AS k FROM (SELECT id AS k FROM t) a(x) JOIN (SELECT uid AS k FROM u) \
             b(y) ON a.x = b.y ORDER BY k DESC",
        )
        .returns(&["2", "1"]),
        sql(
            "SELECT a.x AS k, count(*) FROM (SELECT id AS k FROM t) a(x) JOIN (SELECT uid AS k \
             FROM u) b(y) ON a.x = b.y GROUP BY a.x ORDER BY 1",
        )
        .returns(&["1|1", "2|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
