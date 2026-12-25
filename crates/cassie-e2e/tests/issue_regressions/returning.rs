//! Open issues about returning: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2154.
#[test]
fn should_keep_an_upserts_own_changes_out_of_returning_subqueries() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v BIGINT)",
        "INSERT INTO held VALUES (1, 10), (2, 20), (5, 50)",
    ]);
    let statement = sql(
        "INSERT INTO held VALUES (1, 11), (2, 21) ON CONFLICT (id) DO UPDATE SET v = \
         excluded.v RETURNING id, (SELECT sum(v) FROM held) AS s",
    )
    .returns(&["1|80", "2|80"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2206.
#[test]
fn should_read_the_alias_of_an_insert_in_a_returning_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE tw (k INT PRIMARY KEY, v INT)",
        "CREATE TABLE s (k INT, w INT)",
        "INSERT INTO s VALUES (8, 1), (8, 2), (9, 1)",
    ]);
    let statement = sql(
        "INSERT INTO tw AS i VALUES (8, 1) RETURNING k, (SELECT count(*) FROM s WHERE s.k = \
         i.k)",
    )
    .returns(&["8|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2206.
#[test]
fn should_read_a_quoted_insert_alias_in_a_returning_subquery() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE events ("Key" INT PRIMARY KEY)"#,
        "CREATE TABLE seen (k INT)",
        "INSERT INTO seen VALUES (1), (1), (2)",
    ]);
    let statement = sql(r#"INSERT INTO events AS "NewRow" VALUES (1), (2)
           RETURNING "Key", (SELECT count(*) FROM seen WHERE k = "NewRow"."Key")"#)
    .returns(&["1|2", "2|1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2272.
#[test]
fn should_return_the_whole_row_of_a_source() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n (id INT PRIMARY KEY, r INT)",
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "INSERT INTO n VALUES (1, 0)",
        "INSERT INTO t VALUES (1, 3)",
    ]);
    let script = [
        sql("UPDATE n SET r = 1 FROM t WHERE n.id = t.id RETURNING t").returns(&["(1,3)"]),
        sql("DELETE FROM n USING t WHERE n.id = t.id RETURNING t").returns(&["(1,3)"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2325.
#[test]
fn should_return_the_columns_of_a_source_named_by_schema() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 1)",
        "CREATE TABLE wide (id INT, a INT, b TEXT)",
        "INSERT INTO wide VALUES (1, 5, 'x')",
    ]);
    let statement =
        sql("UPDATE t SET n = 7 FROM public.wide WHERE t.id = wide.id RETURNING public.wide.*")
            .names(&["id", "a", "b"])
            .types(&[23, 23, 25])
            .returns(&["1|5|x"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2344.
#[test]
fn should_refuse_a_window_function_in_returning() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 3)",
    ]);
    let script = [
        sql("UPDATE t SET n = 1 RETURNING sum(n) OVER ()").fails("42P20"),
        sql("SELECT n FROM t").returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2344.
#[test]
fn should_label_quoted_columns_in_returning_without_quotes() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE TABLE "Cap" (id INT PRIMARY KEY, "Nn" INT)"#]);
    let statement = sql(r#"INSERT INTO "Cap" VALUES (1, 2) RETURNING "Cap".*"#)
        .names(&["id", "Nn"])
        .types(&[23, 23])
        .returns(&["1|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2365.
#[test]
fn should_name_a_quoted_target_table_inside_a_returning_expression() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Src" (id INT, n INT)"#,
        r#"INSERT INTO "Src" VALUES (1, 4)"#,
    ]);
    let script = [
        sql(r#"UPDATE "Src" SET n = 0 RETURNING "Src".n + 1"#).returns(&["1"]),
        sql(r#"DELETE FROM "Src" WHERE n = 0 RETURNING "Src".n + 1"#).returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2368.
#[test]
fn should_use_a_whole_row_in_writes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT, n INT)",
        "INSERT INTO held VALUES (1, 1)",
    ]);
    let script = [
        sql("UPDATE held SET n = 4 RETURNING (held).*").returns(&["1|4"]),
        sql("UPDATE held SET n = 5 WHERE held = ROW(1, 4)").completes("UPDATE 1"),
        sql("SELECT n FROM held").returns(&["5"]),
        sql("UPDATE held AS h SET n = 6 WHERE h = ROW(1, 5) RETURNING (h).*").returns(&["1|6"]),
        sql("DELETE FROM held WHERE held = ROW(1, 6) RETURNING (held).*").returns(&["1|6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2440.
#[test]
fn should_calculate_with_the_old_or_new_values_of_decimal_columns() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n NUMERIC(8,2), d DATE)",
        "CREATE TABLE lg (id INT, diff NUMERIC)",
        "INSERT INTO t VALUES (1, 1.50, '2026-01-02')",
    ]);
    let script = [
        sql(
            "UPDATE t SET n = 3.25 RETURNING WITH (OLD AS p, NEW AS q) p.n, p.n + 1, q.n - \
             p.n, p.n > 1",
        )
        .returns(&["1.50|2.50|1.75|t"]),
        sql(
            "UPDATE t SET d = '2026-02-02' RETURNING WITH (OLD AS p, NEW AS q) p.d + 1, q.d - \
             p.d",
        )
        .returns(&["2026-01-03|31"]),
        sql(
            "WITH r AS (UPDATE t SET n = 5 RETURNING WITH (OLD AS p, NEW AS q) q.id, q.n - p.n \
             AS diff) INSERT INTO lg SELECT * FROM r",
        )
        .completes("INSERT 0 1"),
        sql("SELECT * FROM lg").returns(&["1|1.75"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
