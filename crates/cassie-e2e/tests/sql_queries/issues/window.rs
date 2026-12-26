//! Open issues about window: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2339.
#[test]
fn should_use_a_window_function_inside_an_expression() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 3), (2, 5)",
    ]);
    let script = [
        sql("SELECT id, n - lag(n) OVER (ORDER BY id) FROM t").returns(&["1|NULL", "2|2"]),
        sql("SELECT id, 100.0 * n / sum(n) OVER () FROM t")
            .returns(&["1|37.5000000000000000", "2|62.5000000000000000"]),
        sql("SELECT id, coalesce(lag(n) OVER (ORDER BY id), 0) FROM t").returns(&["1|0", "2|3"]),
        sql("SELECT id, (sum(n) OVER (ORDER BY id))::text FROM t").returns(&["1|3", "2|8"]),
        sql(
            "SELECT id, CASE WHEN row_number() OVER (ORDER BY id) = 1 THEN 'first' ELSE \
             'other' END FROM t",
        )
        .returns(&["1|first", "2|other"]),
        sql("SELECT id FROM t ORDER BY row_number() OVER (ORDER BY id DESC)").returns(&["2", "1"]),
        sql("SELECT id, n - lag(n) OVER (ORDER BY id) AS delta FROM t ORDER BY 2 NULLS FIRST")
            .names(&["id", "delta"])
            .types(&[23, 23])
            .returns(&["1|NULL", "2|2"]),
        sql("SELECT id, n - lag(n) OVER (ORDER BY id) AS delta FROM t ORDER BY 3").fails("42P10"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2536.
#[test]
fn should_accept_an_alias_without_as_after_over() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE w1 (id INT PRIMARY KEY, g INT, t TEXT)",
        "INSERT INTO w1 VALUES (1, 1, 'a'), (2, 1, 'b')",
    ]);
    let script = [
        sql("SELECT id, row_number() OVER (ORDER BY id) rn FROM w1")
            .names(&["id", "rn"])
            .types(&[23, 20])
            .returns(&["1|1", "2|2"]),
        sql(r#"SELECT row_number() OVER (ORDER BY id) "Rn" FROM w1"#)
            .names(&["Rn"])
            .types(&[20])
            .returns(&["1", "2"]),
        sql("SELECT rank() OVER w r FROM w1 WINDOW w AS (ORDER BY id)")
            .names(&["r"])
            .types(&[20])
            .returns(&["1", "2"]),
        sql("SELECT coalesce(rank() OVER w, 0) r FROM w1 WINDOW w AS (ORDER BY id)")
            .names(&["r"])
            .types(&[20])
            .returns(&["1", "2"]),
        sql("SELECT row_number() OVER (PARTITION BY a.g ORDER BY a.id) rn FROM w1 a")
            .names(&["rn"])
            .types(&[20])
            .returns(&["1", "2"]),
        sql(
            "SELECT * FROM (SELECT id, row_number() OVER (PARTITION BY g ORDER BY id DESC) rn \
             FROM w1) x WHERE rn = 1",
        )
        .returns(&["2|1"]),
        sql("SELECT count(*) OVER () n FROM w1")
            .names(&["n"])
            .types(&[20])
            .returns(&["2", "2"]),
        sql("SELECT sum(id) OVER (ORDER BY id) total FROM w1")
            .names(&["total"])
            .types(&[20])
            .returns(&["1", "3"]),
        sql("SELECT lag(id) OVER (ORDER BY id) prev FROM w1")
            .names(&["prev"])
            .types(&[23])
            .returns(&["NULL", "1"]),
        sql("SELECT sum(id) FILTER (WHERE id > 1) OVER (ORDER BY id) c FROM w1")
            .names(&["c"])
            .types(&[20])
            .returns(&["NULL", "2"]),
        sql("SELECT a.id FROM w1 a JOIN w1 b ON row_number() OVER () = 1").fails("42P20"),
        sql("SELECT id FROM w1 LIMIT row_number() OVER ()").fails("42P20"),
        sql("SELECT id FROM w1 OFFSET row_number() OVER ()").fails("42P20"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2582.
#[test]
fn should_compute_a_running_sum_of_non_integer_values() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE running_non_integer (id INT PRIMARY KEY, amount DOUBLE PRECISION)",
        "INSERT INTO running_non_integer VALUES (1, 1.25), (2, 2.5), (3, 4.75)",
    ]);
    let statement =
        sql("SELECT id, sum(amount) OVER (ORDER BY id) FROM running_non_integer ORDER BY id")
            .returns(&["1|1.25", "2|3.75", "3|8.5"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2339.
#[test]
fn should_refuse_a_window_function_in_returning() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 3)",
    ]);
    let script = [
        sql("UPDATE t SET n = n RETURNING row_number() OVER ()").fails("42P20"),
        sql("DELETE FROM t RETURNING 1 + count(*) OVER ()").fails("42P20"),
        sql("SELECT id, n FROM t").returns(&["1|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2536.
#[test]
fn should_accept_a_short_alias_after_a_filter_in_views_as_well_as_with_queries() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE w1 (id INT PRIMARY KEY, g INT, t TEXT)",
        "INSERT INTO w1 VALUES (1, 1, 'a'), (2, 1, 'b')",
    ]);
    let script = [
        sql("CREATE VIEW wv AS SELECT id, row_number() OVER (ORDER BY id) rn FROM w1")
            .completes("CREATE VIEW"),
        sql("SELECT * FROM wv ORDER BY id")
            .returns(&["1|1", "2|2"])
            .names(&["id", "rn"]),
        sql(
            "WITH q AS (SELECT id, rank() OVER w r FROM w1 WINDOW w AS (ORDER BY id)) \
             SELECT * FROM q ORDER BY id",
        )
        .returns(&["1|1", "2|2"])
        .names(&["id", "r"]),
        sql("SELECT count(*) FILTER (WHERE id > 1) OVER () n FROM w1")
            .returns(&["1", "1"])
            .names(&["n"]),
        sql("SELECT rank() OVER nope r FROM w1")
            .fails("42704")
            .with_error_field('M', "window \"nope\" does not exist"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2582.
#[test]
fn should_give_rows_with_equal_sort_keys_the_value_at_the_end_of_their_group() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE big (id INT PRIMARY KEY, g INT, n INT)",
        "INSERT INTO big VALUES (1, 1, 4), (2, 1, 6), (3, 2, 1), (4, 3, 9)",
    ]);
    let script = [
        sql(
            "SELECT id, sum(n) OVER (ORDER BY g), count(*) OVER (ORDER BY g), bool_and(n \
             > 3) OVER (ORDER BY g), bool_or(n > 8) OVER (ORDER BY g) FROM big ORDER BY \
             id",
        )
        .returns(&["1|10|2|t|f", "2|10|2|t|f", "3|11|3|f|f", "4|20|4|f|t"]),
        sql(
            "SELECT id, sum(n) FILTER (WHERE n > 3) OVER (ORDER BY g), sum(n * 2) OVER \
             (ORDER BY g) FROM big ORDER BY id",
        )
        .returns(&["1|10|20", "2|10|20", "3|10|22", "4|19|40"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
