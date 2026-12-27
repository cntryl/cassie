//! Open issues about aggregates: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2243.
#[test]
fn should_compute_an_aggregate_over_outer_columns() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (a INT)",
        "CREATE TABLE n (k INT, r INT)",
        "INSERT INTO t VALUES (1), (2)",
        "INSERT INTO n VALUES (1, 5)",
    ]);
    let statement =
        sql("SELECT a, (SELECT max(t.a) FROM n WHERE n.k = 1) FROM t GROUP BY a ORDER BY a")
            .returns(&["1|1", "2|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2351.
#[test]
fn should_format_the_size_of_an_aggregate() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, n BIGINT)",
        "INSERT INTO t VALUES (1, 20480), (2, 20480), (3, 1024)",
    ]);
    let script = [
        sql("SELECT pg_size_pretty(sum(n)) FROM t").returns(&["41 kB"]),
        sql("SELECT pg_size_pretty(count(*)) FROM t").returns(&["3 bytes"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2390.
#[test]
fn should_return_one_row_for_the_type_of_an_aggregate() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE z (x INT)",
        "INSERT INTO z VALUES (1), (2), (3)",
    ]);
    let statement = sql("SELECT pg_typeof(min(x)) FROM z").returns(&["integer"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2484.
#[test]
fn should_aggregate_a_column_that_a_nested_derived_table_renames() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE gi (id INT PRIMARY KEY, x TEXT, n INT)",
        "INSERT INTO gi VALUES (1, 'a', 10), (2, 'b', 20)",
    ]);
    let script = [
        sql("SELECT sum(b) FROM (SELECT b FROM (SELECT x, n FROM gi) i(a, b)) s").returns(&["30"]),
        sql("SELECT avg(b) FROM (SELECT b FROM (SELECT x, n FROM gi) i(a, b)) s")
            .returns(&["15.0000000000000000"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2492.
#[test]
fn should_return_percentile_disc_with_fractions_over_an_enum() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE ev AS ENUM ('z', 'y')",
        "CREATE TABLE ty (id INT PRIMARY KEY, e ev)",
        "INSERT INTO ty VALUES (1, 'z'), (2, 'y')",
    ]);
    let script = [
        sql("SELECT percentile_disc(ARRAY[0.5]) WITHIN GROUP (ORDER BY e) FROM ty")
            .returns(&["{z}"]),
        sql("SELECT count(*) FROM ty").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2492.
#[test]
fn should_return_percentile_disc_with_fractions_over_a_composite() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE pt AS (a INT, b TEXT)",
        "CREATE TABLE ty (id INT PRIMARY KEY, c pt)",
        "INSERT INTO ty VALUES (1, ROW(1, 'b')), (2, ROW(2, 'a'))",
    ]);
    let script = [
        sql("SELECT percentile_disc(ARRAY[0.5]) WITHIN GROUP (ORDER BY c) FROM ty")
            .returns(&[r#"{"(1,b)"}"#]),
        sql("SELECT count(*) FROM ty").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2243.
#[test]
fn should_compute_an_aggregate_over_outer_columns_in_having_order_by_as_well_as_views() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (a INT)",
        "CREATE TABLE n (k INT, r INT)",
        "INSERT INTO t VALUES (1), (2)",
        "INSERT INTO n VALUES (1, 5)",
    ]);
    let script = [
        sql("SELECT a FROM t GROUP BY a HAVING (SELECT max(t.a) FROM n WHERE n.k = 1) > 1")
            .returns(&["2"]),
        sql("SELECT a FROM t GROUP BY a ORDER BY (SELECT max(t.a) FROM n WHERE n.k = 1) DESC")
            .returns(&["2", "1"]),
        sql(
            "CREATE VIEW vw AS SELECT a, (SELECT max(t.a) FROM n WHERE n.k = 1) AS m \
             FROM t GROUP BY a",
        )
        .completes("CREATE VIEW"),
        sql("SELECT * FROM vw ORDER BY a").returns(&["1|1", "2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2351.
#[test]
fn should_format_the_size_of_other_aggregates_as_well_as_window_results() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, n BIGINT)",
        "INSERT INTO t VALUES (1, 20480), (2, 20480), (3, 1024)",
    ]);
    let script = [
        sql("SELECT pg_size_pretty(max(n)), pg_size_pretty(avg(n)) FROM t")
            .returns(&["20 kB|14 kB"]),
        sql(
            "WITH q AS (SELECT sum(n) AS s, count(*) AS c FROM t) SELECT \
             pg_size_pretty(s), pg_size_pretty(c) FROM q",
        )
        .returns(&["41 kB|3 bytes"]),
        sql("SELECT pg_size_pretty(sum(n) OVER ()) FROM t").returns(&["41 kB", "41 kB", "41 kB"]),
        sql("SELECT pg_size_pretty(count(*)) LIKE '% bytes' FROM pg_class").returns(&["t"]),
        sql(
            "SELECT pg_size_pretty(sum(pg_table_size(oid))) IS NOT NULL, \
             pg_size_pretty(sum(length(relname))) IS NOT NULL FROM pg_class WHERE relkind = 'r'",
        )
        .returns(&["t|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2390.
#[test]
fn should_return_one_row_for_the_type_of_an_aggregate_over_no_rows() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE z (x INT)"]);
    let script = [sql("SELECT pg_typeof(min(x)) FROM z").returns(&["integer"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2484.
#[test]
fn should_keep_the_type_of_a_renamed_column_through_more_levels() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE gi (id INT PRIMARY KEY, x TEXT, n INT)",
        "INSERT INTO gi VALUES (1, 'a', 10), (2, 'b', 20)",
    ]);
    let script = [
        sql(
            "SELECT sum(b) FROM (SELECT b FROM (SELECT b FROM (SELECT x, n FROM gi) i(a, \
             b)) s) t",
        )
        .returns(&["30"])
        .types(&[20]),
        sql(
            "SELECT avg(b) FROM (SELECT b FROM (SELECT b FROM (SELECT x, n FROM gi) i(a, \
             b)) s) t",
        )
        .returns(&["15.0000000000000000"])
        .types(&[1700]),
        sql(
            "SELECT a, sum(b) FROM (SELECT a, b FROM (SELECT x, n FROM gi) i(a, b)) s \
             GROUP BY a ORDER BY a",
        )
        .returns(&["a|10", "b|20"])
        .types(&[25, 20]),
        sql("SELECT b FROM (SELECT b FROM (SELECT x, n FROM gi) i(a, b)) s ORDER BY 1")
            .returns(&["10", "20"])
            .types(&[23]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
