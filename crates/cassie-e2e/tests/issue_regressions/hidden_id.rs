//! Open issues about hidden id: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2108.
#[test]
fn should_leave_the_hidden_row_id_out_of_whole_rows() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p1 (k INT PRIMARY KEY, c INT)",
        "INSERT INTO p1 VALUES (1, 2)",
    ]);
    let script = [
        sql("SELECT row_to_json(q) FROM (SELECT * FROM p1) q").returns(&[r#"{"k":1,"c":2}"#]),
        sql("SELECT to_jsonb(q) FROM (SELECT p.*, 1 AS x FROM p1 p) q")
            .returns(&[r#"{"c": 2, "k": 1, "x": 1}"#]),
        sql("SELECT q FROM (SELECT * FROM p1) q").returns(&["(1,2)"]),
        sql("SELECT json_agg(q) FROM (SELECT * FROM p1) q").returns(&[r#"[{"k":1,"c":2}]"#]),
        sql("WITH q AS (SELECT * FROM p1) SELECT row_to_json(q) FROM q")
            .returns(&[r#"{"k":1,"c":2}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2127.
#[test]
fn should_keep_a_user_column_called_id_with_an_underscore() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT)",
        "CREATE TABLE i1 (id INT PRIMARY KEY, email TEXT)",
        r#"CREATE TABLE w1 (k INT PRIMARY KEY, "_ID" TEXT)"#,
        "INSERT INTO n1 VALUES (1, 7)",
        "INSERT INTO i1 VALUES (7, 'ann')",
        "INSERT INTO w1 VALUES (1, 'keep')",
    ]);
    let script = [
        sql("SELECT * FROM (SELECT k AS _id, u FROM n1) c CROSS JOIN i1")
            .names(&["_id", "u", "id", "email"])
            .types(&[23, 20, 23, 25])
            .returns(&["1|7|7|ann"]),
        sql("WITH c AS (SELECT k AS _id, u FROM n1) SELECT * FROM i1 CROSS JOIN c")
            .names(&["id", "email", "_id", "u"])
            .types(&[23, 25, 23, 20])
            .returns(&["7|ann|1|7"]),
        sql("SELECT * FROM (SELECT k AS _id, u FROM n1) c")
            .names(&["_id", "u"])
            .types(&[23, 20])
            .returns(&["1|7"]),
        sql("SELECT * FROM w1 CROSS JOIN i1")
            .names(&["k", "_ID", "id", "email"])
            .types(&[23, 25, 23, 25])
            .returns(&["1|keep|7|ann"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2144.
#[test]
fn should_count_only_declared_columns_in_a_recursive_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE bare (k INT PRIMARY KEY, u INT)",
        "INSERT INTO bare VALUES (1, 5)",
    ]);
    let statement = sql(
        "WITH RECURSIVE r(a, b) AS (SELECT * FROM bare UNION ALL SELECT a + 1, b FROM r WHERE \
         a < 3) SELECT * FROM r",
    )
    .returns(&["1|5", "2|5", "3|5"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2160.
#[test]
fn should_leave_the_hidden_row_id_out_of_create_table_as() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE plain (a INT, b TEXT)",
        "INSERT INTO plain VALUES (1, 'x')",
        "CREATE TABLE copied AS SELECT * FROM plain",
    ]);
    let statement = sql(
        "SELECT column_name FROM information_schema.columns WHERE table_name = 'copied' ORDER \
         BY ordinal_position",
    )
    .returns(&["a", "b"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2182.
#[test]
fn should_count_only_declared_columns_in_a_materialized_view_column_list() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE plain (a INT, b INT)",
        "INSERT INTO plain VALUES (1, 2)",
        "CREATE MATERIALIZED VIEW mv (x, y) AS SELECT * FROM plain",
    ]);
    let statement = sql("SELECT x, y FROM mv").returns(&["1|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2199.
#[test]
fn should_leave_the_hidden_row_id_out_of_star() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (u INT PRIMARY KEY, v INT)",
        "CREATE TABLE k (u INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("SELECT * FROM t ORDER BY u")
            .names(&["u", "v"])
            .types(&[23, 23])
            .returns(&["1|10", "2|20"]),
        sql("INSERT INTO k SELECT * FROM t").completes("INSERT 0 2"),
        sql("SELECT * FROM t EXCEPT SELECT u, v FROM k").returns_nothing(),
        sql("SELECT * FROM t WHERE (u, v) IN (SELECT * FROM t) ORDER BY u")
            .returns(&["1|10", "2|20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2235.
#[test]
fn should_group_by_an_output_called_id() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE loose (k INT, w INT)",
        "INSERT INTO loose VALUES (1, 10), (2, 40), (3, 10)",
    ]);
    let statement = sql("SELECT w AS id, count(*) FROM loose GROUP BY id ORDER BY 1")
        .returns(&["10|2", "40|1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2245.
#[test]
fn should_not_read_a_quoted_capital_id_as_id() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE nn (k INT)", "INSERT INTO nn VALUES (1)"]);
    let statement = sql(r#"SELECT id FROM (SELECT *, 2 AS "ID" FROM nn) q"#).fails("42703");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2334.
#[test]
fn should_create_a_view_over_star_of_tables_without_an_id() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t1 (a INT)",
        "CREATE TABLE t2 (b INT)",
        "INSERT INTO t1 VALUES (1)",
        "INSERT INTO t2 VALUES (2)",
    ]);
    let script = [
        sql("CREATE VIEW v AS SELECT * FROM t1, t2").completes("CREATE VIEW"),
        sql("SELECT * FROM v")
            .names(&["a", "b"])
            .types(&[23, 23])
            .returns(&["1|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2347.
#[test]
fn should_not_store_the_hidden_row_id_with_insert_select_star() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x TEXT, y TEXT)",
        "INSERT INTO g VALUES ('a', 'b')",
        "CREATE TABLE h (x TEXT, y TEXT, z TEXT)",
    ]);
    let script = [
        sql("INSERT INTO h SELECT * FROM g").completes("INSERT 0 1"),
        sql("INSERT INTO h SELECT g.* FROM g").completes("INSERT 0 1"),
        sql("INSERT INTO h WITH w AS (SELECT * FROM g) SELECT * FROM w").completes("INSERT 0 1"),
        sql("SELECT x, y, z FROM h").returns(&["a|b|NULL", "a|b|NULL", "a|b|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2442.
#[test]
fn should_match_a_column_list_over_a_with_query_to_declared_columns() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (m TEXT, x TEXT)",
        "INSERT INTO k VALUES ('b', 'c')",
    ]);
    let script = [
        sql(
            "WITH d AS (SELECT * FROM k) SELECT 1 AS hit WHERE 'b' IN (SELECT z.p FROM d z(p, \
             q))",
        )
        .returns(&["1"]),
        sql(
            "WITH d AS (SELECT * FROM k) SELECT (SELECT z.p FROM d z(p, q)), (SELECT z.q FROM \
             d z(p, q))",
        )
        .returns(&["b|c"]),
        sql(
            "WITH d AS (SELECT * FROM k) SELECT m FROM k WHERE EXISTS (SELECT 1 FROM d z(p, q) \
             WHERE z.p = k.m)",
        )
        .returns(&["b"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2455.
#[test]
fn should_return_a_column_that_returning_calls_id() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x TEXT, y INT)",
        "CREATE TABLE h (p TEXT, q TEXT, r INT)",
    ]);
    let script = [
        sql("INSERT INTO g VALUES ('a', 1) RETURNING x AS id, *")
            .names(&["id", "x", "y"])
            .types(&[25, 25, 23])
            .returns(&["a|a|1"]),
        sql(
            "WITH m AS (UPDATE g SET y = 3 RETURNING x AS id, *) INSERT INTO h SELECT id, x, y \
             FROM m",
        )
        .completes("INSERT 0 1"),
        sql("SELECT p, q, r FROM h").returns(&["a|a|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2483.
#[test]
fn should_read_the_declared_id_of_the_second_table_of_a_using_join() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x TEXT, y TEXT)",
        "INSERT INTO g VALUES ('1', 'gy')",
        "CREATE TABLE gi (id INT PRIMARY KEY, x TEXT, z TEXT)",
        "INSERT INTO gi VALUES (7, '1', 'iz')",
    ]);
    let script = [
        sql("SELECT p, q, r, s FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s)")
            .returns(&["1|gy|7|iz"]),
        sql("SELECT count(*) FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) WHERE r = 7")
            .returns(&["1"]),
        sql("SELECT id FROM (SELECT * FROM g JOIN gi USING (x)) a").returns(&["7"]),
        sql("CREATE VIEW v AS SELECT * FROM g JOIN gi USING (x)").completes("CREATE VIEW"),
        sql("SELECT id FROM v").returns(&["7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_the_source_of_a_delete() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY)",
        "INSERT INTO k VALUES (1), (2)",
    ]);
    let script = [
        sql("DELETE FROM k USING g a WHERE a.id IS NOT NULL").fails("42703"),
        sql("SELECT count(*) FROM k").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_an_unaliased_source_of_a_delete() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY)",
        "INSERT INTO k VALUES (1), (2)",
    ]);
    let script = [
        sql("DELETE FROM k USING g WHERE g.id IS NOT NULL").fails("42703"),
        sql("SELECT count(*) FROM k").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_a_with_query_in_a_delete() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY)",
        "INSERT INTO k VALUES (1), (2)",
    ]);
    let script = [
        sql("WITH w AS (SELECT * FROM g) DELETE FROM k USING w WHERE w.id IS NOT NULL")
            .fails("42703"),
        sql("SELECT count(*) FROM k").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_the_source_of_an_update() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY, n INT)",
        "INSERT INTO k VALUES (1, 0), (2, 0)",
    ]);
    let script = [
        sql("UPDATE k SET n = 1 FROM g a WHERE a.id IS NOT NULL").fails("42703"),
        sql("SELECT id, n FROM k ORDER BY id").returns(&["1|0", "2|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_a_merge_source_before_updating_rows() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY, n INT)",
        "INSERT INTO k VALUES (1, 0), (2, 0)",
    ]);
    let script = [
        sql("MERGE INTO k USING g a ON a.id IS NOT NULL WHEN MATCHED THEN UPDATE SET n = 1")
            .fails("42703"),
        sql("MERGE INTO k USING (SELECT * FROM g) a ON a.id IS NOT NULL WHEN MATCHED THEN UPDATE SET n = 1")
            .fails("42703"),
        sql("SELECT id, n FROM k ORDER BY id").returns(&["1|0", "2|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2605.
#[test]
fn should_accept_a_table_star_beside_an_own_id_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (id INT PRIMARY KEY, n TEXT)",
        "CREATE TABLE g (x TEXT, y INT)",
        "INSERT INTO k VALUES (1, 'a'), (2, 'b')",
        "INSERT INTO g VALUES ('p', 1), ('q', 2)",
    ]);
    let script = [
        sql("CREATE VIEW vs AS SELECT g.*, 2 AS id FROM g").completes("CREATE VIEW"),
        sql("SELECT x, y, id FROM vs ORDER BY x").returns(&["p|1|2", "q|2|2"]),
        sql(
            "UPDATE k SET n = a.x FROM (SELECT g.*, 1 AS \"ID\" FROM g) a WHERE id = 1 AND a.y \
             = 1",
        )
        .completes("UPDATE 1"),
        sql("WITH a AS (SELECT g.* FROM g) DELETE FROM k USING a WHERE id = 2")
            .completes("DELETE 1"),
        sql("SELECT id, n FROM k").returns(&["1|p"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
