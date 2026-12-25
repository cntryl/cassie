//! Open issues about materialized views: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2395.
#[test]
fn should_store_json_values_as_json_in_a_materialized_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE MATERIALIZED VIEW m AS SELECT jsonb_build_object('a', x) AS doc FROM g",
        "CREATE TABLE js (d JSONB)",
        r#"INSERT INTO js VALUES ('{"a": 1}')"#,
        "CREATE MATERIALIZED VIEW m2 AS SELECT d -> 'a' AS e FROM js",
    ]);
    let script = [
        sql("SELECT jsonb_typeof(doc), doc FROM m").returns(&[r#"object|{"a": 1}"#]),
        sql("SELECT jsonb_typeof(e), e FROM m2").returns(&["number|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2400.
#[test]
fn should_find_a_table_through_the_search_path_in_a_materialized_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "CREATE SCHEMA s2",
        "CREATE TABLE s2.kk (x INT)",
        "INSERT INTO g VALUES (1), (2)",
        "INSERT INTO s2.kk VALUES (2)",
        "SET search_path = s2, public",
    ]);
    let script = [
        sql("CREATE MATERIALIZED VIEW m2 AS SELECT g.x FROM g WHERE g.x IN (SELECT x FROM kk)")
            .completes("SELECT 1"),
        sql("SELECT x FROM m2").returns(&["2"]),
        sql("SET search_path = public").completes("SET"),
        sql("CREATE TABLE kk (x INT)").completes("CREATE TABLE"),
        sql("INSERT INTO kk VALUES (1)").completes("INSERT 0 1"),
        sql("REFRESH MATERIALIZED VIEW s2.m2").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT x FROM s2.m2").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2401.
#[test]
fn should_keep_the_schema_of_a_qualified_view_source_after_search_path_changes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE TABLE app.src (k INT)",
        "INSERT INTO app.src VALUES (1)",
        "SET search_path = app, public",
        "CREATE MATERIALIZED VIEW public.kept AS SELECT src.* FROM src",
        "CREATE TABLE public.src (k INT)",
        "INSERT INTO public.src VALUES (2)",
        "SET search_path = public",
        "ALTER TABLE app.src ADD COLUMN extra TEXT",
    ]);
    let script = [
        sql("REFRESH MATERIALIZED VIEW kept").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT * FROM kept").names(&["k"]).returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2401.
#[test]
fn should_refresh_a_materialized_view_over_star_after_a_new_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ba (a INT)",
        "INSERT INTO ba VALUES (1)",
        "CREATE MATERIALIZED VIEW mba AS SELECT * FROM ba",
        "ALTER TABLE ba ADD COLUMN b INT",
    ]);
    let script = [
        sql("REFRESH MATERIALIZED VIEW mba").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT * FROM mba").returns(&["1"]),
        sql("ALTER TABLE ba DROP COLUMN a").fails("2BP01"),
        sql("ALTER TABLE ba DROP COLUMN b").completes("ALTER TABLE"),
        sql("ALTER TABLE ba DROP COLUMN a CASCADE").completes("ALTER TABLE"),
        sql("SELECT * FROM mba").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2502.
#[test]
fn should_group_a_materialized_view_by_the_type_of_each_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (id INT PRIMARY KEY, a TEXT, c CHAR(4))",
        "INSERT INTO k VALUES (1, 'x ', 'q'), (2, 'x', 'q')",
        "CREATE MATERIALIZED VIEW kv AS SELECT * FROM k",
    ]);
    let statement = sql("SELECT a || '|' AS a, count(*) FROM kv GROUP BY kv.a ORDER BY 1")
        .returns(&["x ||1", "x||1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2502.
#[test]
fn should_keep_the_declared_column_types_across_projection_refresh() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (id INT PRIMARY KEY, t TEXT, j JSONB)",
        "INSERT INTO g VALUES (1, '10', '1'), (2, '9', '2')",
        "CREATE MATERIALIZED PROJECTION p AS SELECT id, t, j FROM g",
    ]);
    let query = || {
        sql("SELECT id, t, row_number() OVER (ORDER BY t) FROM p ORDER BY id")
            .returns(&["1|10|1", "2|9|2"])
    };
    let script = [
        query(),
        sql("REFRESH MATERIALIZED PROJECTION p").succeeds(),
        query(),
        sql("SELECT id, count(*) FROM p GROUP BY id ORDER BY id").returns(&["1|1", "2|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2502.
#[test]
fn should_sort_a_materialized_view_by_the_type_of_each_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (id INT PRIMARY KEY, t TEXT, j JSONB)",
        "INSERT INTO g VALUES (1, '10', '1'), (2, '9', '2')",
        "CREATE MATERIALIZED VIEW gv AS SELECT * FROM g",
        "CREATE TABLE r (id INT PRIMARY KEY, j JSONB)",
        r#"INSERT INTO r VALUES (1, '{"a":1}')"#,
        "CREATE MATERIALIZED VIEW rv AS SELECT id, j FROM r",
    ]);
    let script = [
        sql("SELECT t FROM gv ORDER BY t").returns(&["10", "9"]),
        sql("SELECT max(t), min(t) FROM gv").returns(&["9|10"]),
        sql("SELECT id FROM rv ORDER BY id").returns(&["1"]),
        sql("SELECT max(id) FROM rv").returns(&["1"]),
        sql("SELECT DISTINCT id FROM rv").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2503.
#[test]
fn should_distinguish_json_documents_from_sql_null_after_refresh() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n (id INT PRIMARY KEY, j JSON, b JSONB)",
        "INSERT INTO n VALUES (1, NULL, NULL), (2, 'null', 'null'), (3, '\"null\"', '\"null\"')",
        "CREATE MATERIALIZED VIEW v AS SELECT id, j, b FROM n",
    ]);
    let query = || {
        sql("SELECT id, j IS NULL, b IS NULL, json_typeof(j), jsonb_typeof(b) FROM v ORDER BY id")
            .returns(&["1|t|t|NULL|NULL", "2|f|f|null|null", "3|f|f|string|string"])
    };
    let script = [
        query(),
        sql("REFRESH MATERIALIZED VIEW v").succeeds(),
        query(),
        sql("SELECT count(j), count(b), count(*) FROM v").returns(&["2|2|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2503.
#[test]
fn should_keep_sql_null_of_a_json_column_in_a_materialized_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n1 (id INT PRIMARY KEY, j JSONB)",
        r#"INSERT INTO n1 VALUES (1, '{"a":1}'), (2, NULL)"#,
        "CREATE MATERIALIZED VIEW n1v AS SELECT id, j FROM n1",
    ]);
    let script = [
        sql("SELECT id, j IS NULL FROM n1v ORDER BY id").returns(&["1|f", "2|t"]),
        sql("SELECT count(j), count(*) FROM n1v").returns(&["1|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2508.
#[test]
fn should_keep_a_materialized_view_bound_to_a_renamed_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO src VALUES (1, 1)",
        "CREATE MATERIALIZED VIEW mv AS SELECT id, v FROM src",
        "ALTER TABLE src RENAME COLUMN v TO w",
    ]);
    let script = [
        sql("REFRESH MATERIALIZED VIEW mv").completes("REFRESH MATERIALIZED VIEW"),
        sql("ALTER TABLE src ADD COLUMN v TEXT DEFAULT 'secret'").completes("ALTER TABLE"),
        sql("REFRESH MATERIALIZED VIEW mv").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT * FROM mv").returns(&["1|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2508.
#[test]
fn should_keep_a_materialized_view_bound_to_a_renamed_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO src VALUES (1, 1)",
        "CREATE MATERIALIZED VIEW mv AS SELECT id, v FROM src",
        "ALTER TABLE src RENAME TO src_live",
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
    ]);
    let script = [
        sql("REFRESH MATERIALIZED VIEW mv").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT * FROM mv").returns(&["1|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2508.
#[test]
fn should_refuse_to_drop_what_a_materialized_view_uses() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "CREATE MATERIALIZED VIEW mv AS SELECT id, v FROM src",
    ]);
    let script = [
        sql("ALTER TABLE src DROP COLUMN v").fails("2BP01"),
        sql("DROP TABLE src").fails("2BP01"),
        sql("DROP TABLE src CASCADE").completes("DROP TABLE"),
        sql("SELECT * FROM mv").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2508.
#[test]
fn should_follow_a_renamed_column_in_a_materialized_scalar_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (k INT)",
        "INSERT INTO t VALUES (7)",
        "CREATE MATERIALIZED VIEW mv AS SELECT (SELECT t.k FROM t LIMIT 1) AS a",
    ]);
    let script = [
        sql("ALTER TABLE t RENAME COLUMN k TO moved").completes("ALTER TABLE"),
        sql("ALTER TABLE t ADD COLUMN k INT DEFAULT 99").completes("ALTER TABLE"),
        sql("REFRESH MATERIALIZED VIEW mv").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT a FROM mv").returns(&["7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2508.
#[test]
fn should_drop_a_materialized_view_reached_through_a_plain_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (k INT)",
        "CREATE VIEW v AS SELECT k FROM t",
        "CREATE MATERIALIZED VIEW mv AS SELECT k FROM v",
        "CREATE TABLE spare (k INT)",
        "INSERT INTO spare VALUES (42)",
        "CREATE VIEW keep AS SELECT k FROM spare",
    ]);
    let script = [
        sql("DROP VIEW v").fails("2BP01"),
        sql("DROP TABLE t CASCADE").completes("DROP TABLE"),
        sql("SELECT * FROM v").fails("42P01"),
        sql("SELECT * FROM mv").fails("42P01"),
        sql("SELECT * FROM keep").returns(&["42"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2613.
#[test]
fn should_keep_columns_apart_that_differ_only_in_case() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE q ("Num" INT, num INT)"#,
        "INSERT INTO q VALUES (1, 3)",
    ]);
    let script = [
        sql("CREATE MATERIALIZED VIEW m AS SELECT * FROM q").completes("SELECT 1"),
        sql("SELECT * FROM m")
            .names(&["Num", "num"])
            .types(&[23, 23])
            .returns(&["1|3"]),
        sql(r#"CREATE MATERIALIZED VIEW m2 AS SELECT "Num", num FROM q"#).completes("SELECT 1"),
        sql(r#"SELECT num, "Num" FROM m2"#).returns(&["3|1"]),
        sql(r#"CREATE MATERIALIZED VIEW m3 ("Num", num) AS SELECT num, "Num" FROM q"#)
            .completes("SELECT 1"),
        sql("REFRESH MATERIALIZED VIEW m3").completes("REFRESH MATERIALIZED VIEW"),
        sql(r#"SELECT "Num", num FROM m3"#).returns(&["3|1"]),
        sql(r#"CREATE MATERIALIZED VIEW bad AS SELECT "Num", "Num" FROM q"#).fails("42701"),
        sql("CREATE MATERIALIZED VIEW bad (NUM, num) AS SELECT * FROM q").fails("42701"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2613.
#[test]
fn should_keep_columns_apart_in_a_with_query_with_a_short_column_list() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE qc ("My Col" TEXT, "Num" INT, num INT)"#,
        "INSERT INTO qc VALUES ('x', 1, 3)",
    ]);
    let script = [
        sql(r#"WITH p(c0) AS (SELECT * FROM qc) SELECT "Num" FROM p"#).returns(&["1"]),
        sql("WITH p(c0) AS (SELECT * FROM qc) SELECT num, c0 FROM p").returns(&["3|x"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
