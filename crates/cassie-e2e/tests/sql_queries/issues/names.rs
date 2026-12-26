//! Open issues about names: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2165.
#[test]
fn should_refuse_a_wrong_name_for_the_target_of_a_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v BIGINT)",
        "INSERT INTO held VALUES (1, 10)",
    ]);
    let script = [
        sql("UPDATE held t SET v = 2 WHERE held.id = 1").fails("42P01"),
        sql(r#"UPDATE held SET v = 3 WHERE "HELD".id = 1"#).fails("42P01"),
        sql("INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET v = v + 1")
            .fails("42702"),
        sql("INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET v = excluded.v WHERE v > 0")
            .fails("42702"),
        sql("DELETE FROM held t WHERE held.id = 1").fails("42P01"),
        sql(r#"DELETE FROM held WHERE "HELD".id = 1"#).fails("42P01"),
        sql("SELECT v FROM held").returns(&["10"]),
        sql("INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET v = held.v + 1 WHERE held.v > 0")
            .completes("INSERT 0 1"),
        sql("SELECT v FROM held").returns(&["11"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2201.
#[test]
fn should_resolve_a_quoted_table_with_capitals_inside_lateral() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "TW" (k INT PRIMARY KEY, v INT)"#,
        "CREATE TABLE s (k INT, w INT)",
        r#"INSERT INTO "TW" VALUES (1, 100)"#,
        "INSERT INTO s VALUES (7, 70)",
    ]);
    let statement = sql(
        "SELECT s.k, s.w, l.v FROM s CROSS JOIN LATERAL (SELECT \"TW\".v FROM \"TW\" WHERE \
         \"TW\".k = 1) l",
    )
    .returns(&["7|70|100"]);
    let correlated = sql(
        "SELECT s.k, s.w, l.v FROM s CROSS JOIN LATERAL (SELECT \"TW\".v FROM \"TW\" WHERE \
         \"TW\".k = 1 AND s.w = 70) l",
    )
    .returns(&["7|70|100"]);

    // Act
    let differences = database.differences(&[statement, correlated]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2274.
#[test]
fn should_accept_the_schema_before_a_column_of_a_write_target() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE users (id INT PRIMARY KEY, s TEXT)",
        "INSERT INTO users VALUES (1, 'a')",
    ]);
    let script = [
        sql("UPDATE users SET s = 'b' WHERE public.users.id = 1").completes("UPDATE 1"),
        sql("SELECT s FROM users").returns(&["b"]),
        sql("DELETE FROM users WHERE public.users.id = 1").completes("DELETE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2292.
#[test]
fn should_refuse_a_table_name_in_the_wrong_case_in_a_write() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE SCHEMA "S3""#,
        r#"CREATE TABLE "S3"."W4" (id INT PRIMARY KEY, v INT)"#,
        "CREATE TABLE src (id INT)",
    ]);
    let statement = sql(
        "UPDATE \"S3\".\"W4\" SET v = 1 WHERE EXISTS (SELECT 1 FROM src WHERE src.id = \
         S3.\"W4\".id)",
    )
    .fails("42P01");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2297.
#[test]
fn should_name_a_write_target_by_schema_with_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE usr (id INT PRIMARY KEY, n INT)",
        "INSERT INTO usr VALUES (1, 1)",
        "CREATE SCHEMA app",
        r#"CREATE TABLE app."User" (id INT PRIMARY KEY, n INT)"#,
        r#"INSERT INTO app."User" VALUES (1, 1)"#,
    ]);
    let script = [
        sql("UPDATE usr SET n = 5 WHERE public.usr.id = 1 RETURNING n").returns(&["5"]),
        sql(
            "INSERT INTO usr VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET n = public.usr.n + \
             excluded.n RETURNING n",
        )
        .returns(&["10"]),
        sql(
            "INSERT INTO app.\"User\" VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET n = \
             app.\"User\".n + excluded.n RETURNING n",
        )
        .returns(&["6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2298.
#[test]
fn should_create_objects_under_a_quoted_name_with_a_space() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(r#"CREATE VIEW "v w" AS SELECT 1 AS id"#).completes("CREATE VIEW"),
        sql(r#"SELECT id FROM "v w""#).returns(&["1"]),
        sql(r#"CREATE SEQUENCE "s q""#).completes("CREATE SEQUENCE"),
        sql(r#"CREATE DOMAIN "d d" AS INT"#).completes("CREATE DOMAIN"),
        sql(r#"CREATE TYPE "e e" AS ENUM ('a')"#).completes("CREATE TYPE"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2301.
#[test]
fn should_write_to_a_table_from_one_of_the_same_name_in_another_schema() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE TABLE public.usr (id INT, v INT)",
        "CREATE TABLE app.usr (id INT, v INT)",
        "INSERT INTO public.usr VALUES (1, 0)",
        "INSERT INTO app.usr VALUES (1, 7)",
    ]);
    let script = [
        sql("UPDATE public.usr SET v = app.usr.v FROM app.usr WHERE public.usr.id = app.usr.id")
            .completes("UPDATE 1"),
        sql("SELECT v FROM public.usr").returns(&["7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2326.
#[test]
fn should_refuse_a_table_name_that_two_schemas_share() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE TABLE src (id INT, n INT)",
        "INSERT INTO src VALUES (1, 900)",
        "CREATE TABLE app.src (id INT, n INT)",
        "INSERT INTO app.src VALUES (1, 5)",
        "CREATE TABLE t (id INT)",
        "INSERT INTO t VALUES (1)",
    ]);
    let script = [
        sql("SELECT src.n FROM app.src, src WHERE src.n > 500").fails("42P09"),
        sql("DELETE FROM t USING app.src, src WHERE t.id = src.id AND src.n > 500").fails("42P09"),
        sql("SELECT app.src.n FROM app.src, src").returns(&["5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2330.
#[test]
fn should_read_the_right_one_of_two_sources_with_the_same_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE TABLE src (id INT, n INT)",
        "INSERT INTO src VALUES (1, 900)",
        "CREATE TABLE app.src (id INT, n INT)",
        "INSERT INTO app.src VALUES (1, 5)",
        "CREATE TABLE held (id INT PRIMARY KEY, n INT)",
        "INSERT INTO held VALUES (1, 1)",
    ]);
    let script = [
        sql("UPDATE held SET n = app.src.n FROM src, app.src WHERE held.id = app.src.id")
            .completes("UPDATE 1"),
        sql("SELECT n FROM held").returns(&["5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2331.
#[test]
fn should_accept_the_schema_of_a_source_that_from_names_without_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE cap (id INT, n INT)",
        "INSERT INTO cap VALUES (1, 9)",
        "CREATE TABLE held (id INT PRIMARY KEY, n INT)",
        "INSERT INTO held VALUES (1, 1)",
    ]);
    let script = [
        sql("UPDATE held SET n = public.cap.n FROM cap WHERE held.id = cap.id")
            .completes("UPDATE 1"),
        sql("SELECT n FROM held").returns(&["9"]),
        sql("DELETE FROM held USING cap WHERE held.id = public.cap.id").completes("DELETE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2342.
#[test]
fn should_name_a_source_with_capitals_by_its_schema_in_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t11 (id INT PRIMARY KEY, n INT)",
        r#"CREATE TABLE "S11" (id INT PRIMARY KEY, n INT)"#,
        "INSERT INTO t11 VALUES (1, 0)",
        r#"INSERT INTO "S11" VALUES (1, 6)"#,
    ]);
    let script = [
        sql(
            "UPDATE t11 SET n = (SELECT public.\"S11\".n FROM \"S11\" WHERE \"S11\".id = \
             t11.id) FROM public.\"S11\" WHERE t11.id = public.\"S11\".id",
        )
        .completes("UPDATE 1"),
        sql("SELECT n FROM t11").returns(&["6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2343.
#[test]
fn should_read_a_quoted_column_of_a_derived_table_in_a_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 3)",
    ]);
    let script = [
        sql(r#"UPDATE t SET n = x."N" FROM (SELECT 1 AS "Id", 9 AS "N") x WHERE t.id = x."Id""#)
            .completes("UPDATE 1"),
        sql(
            "WITH x AS (SELECT 1 AS \"Id\", 10 AS \"N\") UPDATE t SET n = x.\"N\" FROM x WHERE \
             t.id = x.\"Id\" RETURNING n",
        )
        .returns(&["10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2354.
#[test]
fn should_accept_the_current_database_before_a_schema_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE TABLE app.t (id INT PRIMARY KEY, w INT)",
        "INSERT INTO app.t VALUES (3, 1)",
    ]);
    let script = [
        sql("SELECT * FROM postgres.app.t").returns(&["3|1"]),
        sql("SELECT postgres.app.t.w FROM postgres.app.t").returns(&["1"]),
        sql("UPDATE postgres.app.t SET w = 11 WHERE id = 3").completes("UPDATE 1"),
        sql("INSERT INTO postgres.app.t VALUES (4, 2)").completes("INSERT 0 1"),
        sql("DELETE FROM postgres.app.t WHERE id = 4").completes("DELETE 1"),
        sql("SELECT * FROM other.app.t").fails("0A000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2357.
#[test]
fn should_refuse_names_that_postgresql_refuses() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (id INT PRIMARY KEY, n INT)",
        "INSERT INTO u VALUES (1, 1)",
        r#"CREATE TABLE "TW" (id INT PRIMARY KEY, v INT)"#,
    ]);
    let script = [
        sql("INSERT INTO u VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET n = n + 1").fails("42702"),
        sql("SELECT id AS a FROM u UNION SELECT n FROM u ORDER BY n").fails("42703"),
        sql("SELECT id FROM u UNION SELECT 7 ORDER BY u.id").fails("42P01"),
        sql(r#"SELECT id AS "K" FROM u UNION SELECT 7 ORDER BY k"#).fails("42703"),
        sql(r#"SELECT tw.v FROM "TW""#).fails("42P01"),
        sql(r#"SELECT "Tw".v FROM "TW""#).fails("42P01"),
        sql(r#"SELECT "TW".v FROM "TW""#).returns(&[]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2367.
#[test]
fn should_refuse_a_table_name_that_from_lists_twice() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT)",
        "CREATE TABLE cap (id INT)",
        "INSERT INTO t VALUES (1), (2)",
    ]);
    let script = [
        sql("SELECT count(*) FROM t, t").fails("42712"),
        sql("SELECT count(*) FROM t JOIN t ON true").fails("42712"),
        sql("SELECT count(*) FROM t x, cap x").fails("42712"),
        sql("SELECT count(*) FROM t, cap AS t").fails("42712"),
        sql(r#"SELECT count(*) FROM t AS "T", cap AS t"#).returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2397.
#[test]
fn should_create_an_index_beside_a_serial_table_with_a_dot_in_its_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE plain (v INT)",
        r#"CREATE TABLE "Q.t" (id SERIAL, v INT)"#,
    ]);
    let statement = sql("CREATE INDEX pi ON plain (v)").completes("CREATE INDEX");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2397.
#[test]
fn should_create_an_index_beside_a_table_with_a_quote_in_its_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE plain (v INT)",
        r#"CREATE TABLE "a""b" (id SERIAL, v INT)"#,
    ]);
    let statement = sql("CREATE INDEX pi ON plain (v)").completes("CREATE INDEX");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2409.
#[test]
fn should_read_a_calculated_column_with_a_quoted_name() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (n INT)", "INSERT INTO t VALUES (7)"]);
    let script = [
        sql(r#"SELECT s."Total" FROM (SELECT n * 2 AS "Total" FROM t) s"#).returns(&["14"]),
        sql(r#"SELECT s."Total" FROM (SELECT count(*) AS "Total" FROM t) s"#).returns(&["1"]),
        sql(r#"SELECT * FROM (SELECT n * 2 AS "Total" FROM t) s WHERE s."Total" > 1"#)
            .returns(&["14"]),
        sql(r#"WITH s AS (SELECT n * 2 AS "Total" FROM t) SELECT "Total" FROM s"#).returns(&["14"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2416.
#[test]
fn should_accept_a_dot_in_the_alias_of_a_written_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y TEXT)",
        "CREATE TABLE a (x INT, y TEXT)",
        "INSERT INTO g VALUES (1, 'new')",
        "INSERT INTO a VALUES (1, 'old')",
    ]);
    let script = [
        sql(r#"UPDATE a AS "q.r" SET y = g.y FROM g WHERE "q.r".x = g.x"#).completes("UPDATE 1"),
        sql("SELECT y FROM a").returns(&["new"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2416.
#[test]
fn should_refuse_to_compare_timetz_with_interval() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (z TIMETZ, n INTERVAL)"]);
    let statement = sql("SELECT count(*) FROM t WHERE z = n").fails("42883");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2416.
#[test]
fn should_keep_the_varchar_type_of_coalesce() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (a VARCHAR(5))",
        "INSERT INTO e VALUES ('a')",
    ]);
    let statement =
        sql("SELECT pg_typeof(coalesce(a, 'x')) FROM e").returns(&["character varying"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2425.
#[test]
fn should_read_the_table_of_the_search_path_beside_tables_of_the_same_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE SCHEMA s2",
        "CREATE SCHEMA s3",
        "CREATE SCHEMA s4",
        "CREATE SCHEMA s5",
        "CREATE SCHEMA s6",
        "CREATE SCHEMA s7",
        "CREATE SCHEMA s8",
        "CREATE TABLE t (id INT PRIMARY KEY, k INT, v INT)",
        "INSERT INTO t VALUES (1, 1, 10), (2, 2, 20)",
        "CREATE TABLE s1.t (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s2.t (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s3.t (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s4.t (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s5.t (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s6.t (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s7.t (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s8.t (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE u (id INT PRIMARY KEY, k INT, v INT)",
        "INSERT INTO u VALUES (1, 1, 10), (2, 2, 20)",
        "CREATE TABLE s1.u (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s2.u (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s3.u (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s4.u (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s5.u (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s6.u (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s7.u (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s8.u (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE w (id INT PRIMARY KEY, k INT, v INT)",
        "INSERT INTO w VALUES (1, 1, 10), (2, 2, 20)",
        "CREATE TABLE s1.w (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s2.w (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s3.w (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s4.w (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s5.w (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s6.w (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s7.w (id INT PRIMARY KEY, k INT, z INT)",
        "CREATE TABLE s8.w (id INT PRIMARY KEY, k INT, z INT)",
    ]);
    let script = [
        sql("SELECT v FROM t AS v ORDER BY k LIMIT 1").returns(&["10"]),
        sql("SELECT v FROM s1.t AS v LIMIT 1").returns(&[]),
        sql("SELECT v, v.v FROM t AS v ORDER BY k LIMIT 1").returns(&["10|10"]),
        sql("SELECT v, (SELECT max(x.v) FROM t AS x) FROM t ORDER BY id")
            .returns(&["10|20", "20|20"]),
        sql("SELECT v FROM u AS v ORDER BY k LIMIT 1").returns(&["10"]),
        sql("SELECT v, (SELECT max(x.v) FROM u AS x) FROM u ORDER BY id")
            .returns(&["10|20", "20|20"]),
        sql("SELECT v FROM w AS v ORDER BY k LIMIT 1").returns(&["10"]),
        sql("SELECT v, (SELECT max(x.v) FROM w AS x) FROM w ORDER BY id")
            .returns(&["10|20", "20|20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2485.
#[test]
fn should_read_a_quoted_column_beside_a_short_column_list() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE qc ("My Col" TEXT, "Num" INT, num INT)"#,
        "INSERT INTO qc VALUES ('a', 1, 3), ('b', 2, 2)",
    ]);
    let script = [
        sql(r#"SELECT r."Num" FROM qc r(c0) ORDER BY c0"#).returns(&["1", "2"]),
        sql("SELECT * FROM qc r(c0) ORDER BY c0")
            .names(&["c0", "Num", "num"])
            .types(&[25, 23, 23])
            .returns(&["a|1|3", "b|2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2617.
#[test]
fn should_test_a_whole_row_for_null_beside_a_column_with_capitals() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE wr (id INT PRIMARY KEY, "Body" TEXT, n INT)"#,
        "INSERT INTO wr VALUES (1, 'a', 1), (2, NULL, 2)",
    ]);
    let script = [
        sql("SELECT count(*) FROM wr WHERE wr IS NOT NULL").returns(&["1"]),
        sql("SELECT count(*) FROM wr x WHERE x IS NOT NULL").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_name_quoted_computed_columns_of_derived_tables() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Src" (id INT PRIMARY KEY, "My Col" INT)"#,
        r#"INSERT INTO "Src" VALUES (1, 5), (2, 4)"#,
    ]);
    let script = [sql(r#"SELECT d."My Sum" FROM (SELECT "My Col" + 1 AS "My Sum" FROM "Src") d ORDER BY d."My Sum""#).names(&["My Sum"]).returns(&["5", "6"]), sql(r#"WITH c AS (SELECT "My Col" * 2 AS "Twice It" FROM "Src") SELECT * FROM c ORDER BY "Twice It""#).names(&["Twice It"]).returns(&["8", "10"]), sql(r#"SELECT "Src".id FROM "Src" ORDER BY "Src"."My Col""#).names(&["id"]).returns(&["2", "1"]), sql(r#"SELECT CASE WHEN id = 1 THEN 1 ELSE 2 END, EXISTS (SELECT 1), coalesce(id, 1), id::text FROM "Src" ORDER BY id"#).names(&["case", "exists", "coalesce", "id"]).returns(&["1|t|1|1", "2|t|2|2"]), sql(r#"UPDATE "Src" SET "My Col" = 9 WHERE "Src".id = 1 RETURNING "Src"."My Col", "Src".id"#).returns(&["9|1"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_run_ddl_on_names_with_capitals_or_spaces() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE SCHEMA "x y""#]);
    let script = [
        sql(r#"CREATE TABLE "x y"."t t" ("a b" INT PRIMARY KEY)"#).completes("CREATE TABLE"),
        sql(r#"CREATE VIEW "v w" AS SELECT "a b" FROM "x y"."t t""#).completes("CREATE VIEW"),
        sql(r#"CREATE INDEX "i i" ON "x y"."t t" ("a b" DESC)"#).completes("CREATE INDEX"),
        sql(r#"INSERT INTO "x y"."t t" VALUES (1)"#).completes("INSERT 0 1"),
        sql(r#"SELECT * FROM "v w""#).returns(&["1"]),
        sql("BEGIN").completes("BEGIN"),
        sql(r#"SAVEPOINT "My Point""#).completes("SAVEPOINT"),
        sql(r#"INSERT INTO "x y"."t t" VALUES (2)"#).completes("INSERT 0 1"),
        sql(r#"ROLLBACK TO SAVEPOINT "My Point""#).completes("ROLLBACK"),
        sql(r#"RELEASE SAVEPOINT "My Point""#).completes("RELEASE"),
        sql("COMMIT").completes("COMMIT"),
        sql(r#"SELECT count(*) FROM "x y"."t t""#).returns(&["1"]),
        sql(r#"DROP INDEX "x y"."i i", "x y"."none""#).fails("42704"),
        sql(r#"DROP INDEX IF EXISTS "x y"."i i", "x y"."none""#).completes("DROP INDEX"),
        sql(r#"DROP VIEW "v w""#).completes("DROP VIEW"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2292.
#[test]
fn should_give_each_case_of_a_schema_its_own_table_in_a_write() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE SCHEMA "S3""#,
        r#"CREATE TABLE "S3"."W4" (id INT PRIMARY KEY, v INT)"#,
        "CREATE TABLE src (id INT)",
        r#"INSERT INTO "S3"."W4" VALUES (1, 0)"#,
        "INSERT INTO src VALUES (1)",
    ]);
    let script = [
        sql(r#"DELETE FROM "S3"."W4" WHERE EXISTS (SELECT 1 FROM src WHERE src.id = S3."W4".id)"#).fails("42P01"),
        sql("CREATE SCHEMA s3").completes("CREATE SCHEMA"),
        sql(r#"CREATE TABLE s3."W4" (id INT PRIMARY KEY, v INT)"#).completes("CREATE TABLE"),
        sql(r#"INSERT INTO s3."W4" VALUES (1, 0)"#).completes("INSERT 0 1"),
        sql(r#"UPDATE "S3"."W4" SET v = 1 WHERE EXISTS (SELECT 1 FROM src WHERE src.id = "S3"."W4".id)"#).completes("UPDATE 1"),
        sql(r#"UPDATE s3."W4" SET v = 2 WHERE EXISTS (SELECT 1 FROM src WHERE src.id = S3."W4".id)"#).completes("UPDATE 1"),
        sql(r#"SELECT v, (SELECT v FROM s3."W4") FROM "S3"."W4""#).returns(&["1|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2298.
#[test]
fn should_use_rename_as_well_as_drop_objects_whose_name_has_a_space() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(r#"CREATE VIEW "v w" AS SELECT 1 AS id"#).completes("CREATE VIEW"),
        sql(r#"SELECT id FROM "v w""#).returns(&["1"]),
        sql(r#"DROP VIEW "v w""#).completes("DROP VIEW"),
        sql(r#"CREATE SEQUENCE "s q""#).completes("CREATE SEQUENCE"),
        sql(r#"SELECT nextval('"s q"')"#).returns(&["1"]),
        sql(r#"ALTER SEQUENCE "s q" RENAME TO "s r""#).completes("ALTER SEQUENCE"),
        sql(r#"SELECT nextval('"s r"')"#).returns(&["2"]),
        sql(r#"DROP SEQUENCE "s r""#).completes("DROP SEQUENCE"),
        sql(r#"CREATE DOMAIN "d d" AS INT"#).completes("CREATE DOMAIN"),
        sql(r#"CREATE TABLE ud (v "d d")"#).completes("CREATE TABLE"),
        sql("INSERT INTO ud VALUES (4)").completes("INSERT 0 1"),
        sql("SELECT v FROM ud").returns(&["4"]),
        sql("DROP TABLE ud").completes("DROP TABLE"),
        sql(r#"ALTER DOMAIN "d d" RENAME TO "d e""#).completes("ALTER DOMAIN"),
        sql(r#"DROP DOMAIN "d e""#).completes("DROP DOMAIN"),
        sql(r#"CREATE TYPE "e e" AS ENUM ('a')"#).completes("CREATE TYPE"),
        sql(r#"CREATE TABLE ue (v "e e")"#).completes("CREATE TABLE"),
        sql("INSERT INTO ue VALUES ('a')").completes("INSERT 0 1"),
        sql("SELECT v FROM ue").returns(&["a"]),
        sql("DROP TABLE ue").completes("DROP TABLE"),
        sql(r#"ALTER TYPE "e e" RENAME TO "e f""#).completes("ALTER TYPE"),
        sql(r#"DROP TYPE "e f""#).completes("DROP TYPE"),
        sql("CREATE VIEW v w AS SELECT 1").fails("42601"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2298.
#[test]
fn should_index_as_well_as_alter_a_table_whose_name_has_a_space() {
    // Arrange
    let mut database =
        Database::with(&[r#"CREATE TABLE "my tab" (id INT PRIMARY KEY, "a b" INT)"#]);
    let script = [
        sql(r#"CREATE INDEX i1 ON "my tab" ("a b")"#).completes("CREATE INDEX"),
        sql(r#"ALTER TABLE "my tab" ADD COLUMN "c d" TEXT"#).completes("ALTER TABLE"),
        sql(r#"ALTER TABLE "my tab" RENAME COLUMN "a b" TO "x y""#).completes("ALTER TABLE"),
        sql(r#"INSERT INTO "my tab" VALUES (1, 2, 'z')"#).completes("INSERT 0 1"),
        sql(r#"ALTER TABLE "my tab" RENAME TO "other tab""#).completes("ALTER TABLE"),
        sql(r#"SELECT "x y", "c d" FROM "other tab""#).returns(&["2|z"]),
        sql(r#"TRUNCATE "other tab""#).completes("TRUNCATE TABLE"),
        sql(r#"DROP TABLE "other tab""#).completes("DROP TABLE"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2342.
#[test]
fn should_name_a_source_with_capitals_in_every_subquery_of_a_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t11 (id INT PRIMARY KEY, n INT)",
        r#"CREATE TABLE "S11" (id INT PRIMARY KEY, n INT)"#,
        "INSERT INTO t11 VALUES (1, 0)",
        r#"INSERT INTO "S11" VALUES (1, 6), (2, 8)"#,
    ]);
    let script = [
        sql(r#"UPDATE t11 SET n = 5 FROM public."S11" WHERE t11.id = public."S11".id AND EXISTS (SELECT 1 FROM "S11" WHERE public."S11".id = t11.id) RETURNING t11.id, t11.n"#).returns(&["1|5"]),
        sql(r#"UPDATE t11 SET n = 4 FROM public."S11" WHERE t11.id = public."S11".id RETURNING t11.id, (SELECT public."S11".n FROM "S11" WHERE "S11".id = t11.id)"#).returns(&["1|6"]),
        sql(r#"MERGE INTO t11 USING public."S11" ON t11.id = public."S11".id WHEN MATCHED THEN UPDATE SET n = (SELECT public."S11".n + 1 FROM "S11" WHERE "S11".id = t11.id)"#).completes("MERGE 1"),
        sql("SELECT n FROM t11").returns(&["7"]),
        sql(r#"UPDATE t11 SET n = (SELECT public."S11".n FROM "S11" WHERE "S11".id = 2) FROM public."S11" WHERE t11.id = public."S11".id"#).completes("UPDATE 1"),
        sql("SELECT n FROM t11").returns(&["8"]),
        sql(r#"DELETE FROM t11 USING public."S11" WHERE t11.id = public."S11".id AND EXISTS (SELECT 1 FROM "S11" WHERE public."S11".id = t11.id AND public."S11".n = 6) RETURNING t11.id"#).returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2357.
#[test]
fn should_refuse_an_order_by_name_that_an_output_shares_with_a_star() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, x TEXT, n INT)",
        "INSERT INTO d VALUES (1, 'b', 10), (2, 'a', 20)",
    ]);
    let script = [
        sql("SELECT x AS n, * FROM d ORDER BY n").fails("42702"),
        sql("SELECT n AS id, * FROM d ORDER BY id").fails("42702"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2357.
#[test]
fn should_refuse_a_bare_name_that_two_relations_of_a_write_have() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE kd (n TEXT)",
        "INSERT INTO kd VALUES ('1')",
        "CREATE TABLE gi (id INT PRIMARY KEY, x TEXT)",
        "INSERT INTO gi VALUES (1, '1'), (2, '1')",
        "CREATE TABLE e2 (w INT)",
        "INSERT INTO e2 VALUES (1)",
    ]);
    let script = [
        sql("DELETE FROM kd USING gi a, gi b WHERE a.id < b.id AND EXISTS (SELECT 1 FROM e2 WHERE x = kd.n)").fails("42702"),
        sql("SELECT count(*) FROM kd").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2367.
#[test]
fn should_accept_one_table_name_from_two_schemas() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE SCHEMA other",
        "CREATE TABLE app.src (id INT)",
        "CREATE TABLE other.src (id INT)",
        "INSERT INTO app.src VALUES (1)",
        "INSERT INTO other.src VALUES (2), (3)",
    ]);
    let script = [
        sql("SELECT count(*) FROM app.src, other.src").returns(&["2"]),
        sql("SELECT app.src.id, other.src.id FROM app.src JOIN other.src ON true ORDER BY 2")
            .returns(&["1|2", "1|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2397.
#[test]
fn should_run_ddl_beside_relations_with_dots_quotes_as_well_as_spaces_in_their_names() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE plain (v INT)",
        r#"CREATE TABLE "s p.t" (id SERIAL, v INT)"#,
        r#"CREATE TABLE "a""b.c" (id SERIAL)"#,
        r#"CREATE SEQUENCE "s.q""#,
        r#"CREATE SEQUENCE "s""q""#,
    ]);
    let script = [
        sql("CREATE INDEX pi ON plain (v)").completes("CREATE INDEX"),
        sql("CREATE TABLE later (v SERIAL)").completes("CREATE TABLE"),
        sql("CREATE VIEW lv AS SELECT v FROM plain").completes("CREATE VIEW"),
        sql("CREATE SEQUENCE ls").completes("CREATE SEQUENCE"),
        sql("ALTER TABLE plain ADD COLUMN w INT").completes("ALTER TABLE"),
        sql("DROP INDEX pi").completes("DROP INDEX"),
        sql("DROP TABLE later").completes("DROP TABLE"),
        sql(r#"SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public' AND table_name IN ('plain', 's p.t', 'a"b.c', 'lv')"#).returns(&["4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2409.
#[test]
fn should_read_calculated_quoted_names_in_every_clause_as_well_as_in_writes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (n INT)",
        "INSERT INTO t VALUES (7), (8)",
        "CREATE TABLE w (id INT, v INT)",
        "INSERT INTO w VALUES (14, 0), (16, 0)",
    ]);
    let script = [
        sql(r#"SELECT s."My.Total" FROM (SELECT n * 2 AS "My.Total" FROM t) s ORDER BY s."My.Total""#).returns(&["14", "16"]),
        sql(r#"SELECT s."a total", count(*) FROM (SELECT n * 2 AS "a total" FROM t) s GROUP BY s."a total" ORDER BY "a total""#).returns(&["14|1", "16|1"]),
        sql(r#"SELECT s."K.1", count(*) FROM (SELECT n * 2 AS "K.1" FROM t) s GROUP BY s."K.1" ORDER BY "K.1""#).returns(&["14|1", "16|1"]),
        sql(r#"SELECT a."Key" FROM (SELECT n + 1 AS "Key" FROM t) a JOIN (SELECT n + 1 AS "Key" FROM t) b ON a."Key" = b."Key" ORDER BY 1"#).returns(&["8", "9"]),
        sql(r#"SELECT a."K.1", b."New V" FROM (SELECT n * 2 AS "K.1" FROM t) a JOIN (SELECT n * 2 AS "New V" FROM t) b ON a."K.1" = b."New V" ORDER BY a."K.1""#).returns(&["14|14", "16|16"]),
        sql(r#"SELECT s."Total", s.total FROM (SELECT n * 2 AS "Total", n * 3 AS total FROM t WHERE n = 7) s"#).names(&["Total", "total"]).returns(&["14|21"]),
        sql(r#"UPDATE w SET v = s."New V" FROM (SELECT n * 2 AS "K.1", n + 100 AS "New V" FROM t) s WHERE w.id = s."K.1""#).completes("UPDATE 2"),
        sql(r#"INSERT INTO w SELECT s."K.1", s."K.1" FROM (SELECT n * 2 AS "K.1" FROM t) s"#).completes("INSERT 0 2"),
        sql(r#"DELETE FROM w USING (SELECT n * 2 AS "K.1" FROM t WHERE n = 8) s WHERE w.id = s."K.1""#).completes("DELETE 2"),
        sql("SELECT id, v FROM w ORDER BY id, v").returns(&["14|14", "14|107"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2416.
#[test]
fn should_accept_a_dot_in_the_alias_of_a_deleted_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y TEXT)",
        "CREATE TABLE a (x INT, y TEXT)",
        "INSERT INTO g VALUES (1, 'new')",
        "INSERT INTO a VALUES (1, 'old'), (2, 'two')",
    ]);
    let script = [
        sql(r#"DELETE FROM a AS "q.r" USING g WHERE "q.r".x = g.x"#).completes("DELETE 1"),
        sql(r#"UPDATE a AS "q.r" SET y = 'z' WHERE "q.r".x = 2"#).completes("UPDATE 1"),
        sql("SELECT x, y FROM a").returns(&["2|z"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2485.
#[test]
fn should_write_from_a_source_with_a_short_column_list_by_a_quoted_column() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE qc ("My Col" TEXT, "Num" INT, num INT)"#,
        "INSERT INTO qc VALUES ('a', 1, 3), ('b', 2, 2)",
        "CREATE TABLE tgt (id INT, s TEXT)",
        "INSERT INTO tgt VALUES (1, ''), (2, '')",
    ]);
    let script = [
        sql(r#"UPDATE tgt SET s = r."Num"::text || r.c0 FROM qc r(c0) WHERE tgt.id = r."Num""#).completes("UPDATE 2"),
        sql("SELECT id, s FROM tgt ORDER BY id").returns(&["1|1a", "2|2b"]),
        sql(r#"INSERT INTO tgt SELECT r."Num" + 10, r.c0 FROM qc r(c0)"#).completes("INSERT 0 2"),
        sql(r#"DELETE FROM tgt USING qc r(c0) WHERE tgt.id = r."Num""#).completes("DELETE 2"),
        sql(r#"MERGE INTO tgt USING qc r(c0) ON tgt.id = r."Num" + 10 WHEN MATCHED AND r."Num" = 1 THEN DELETE"#).completes("MERGE 1"),
        sql("SELECT id, s FROM tgt").returns(&["12|b"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2617.
#[test]
fn should_test_whole_rows_with_capital_columns_for_null_as_well_as_in_joins() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE wr (id INT PRIMARY KEY, "Body" TEXT, n INT)"#,
        "INSERT INTO wr VALUES (1, 'a', 1), (2, NULL, 2)",
    ]);
    let script = [
        sql("SELECT count(*) FROM wr WHERE wr IS NULL").returns(&["0"]),
        sql("SELECT count(*) FROM wr x WHERE x IS NULL").returns(&["0"]),
        sql("SELECT count(*) FROM wr a JOIN wr b ON a.id = b.id WHERE b IS NOT NULL")
            .returns(&["1"]),
        sql("SELECT count(*) FROM wr a LEFT JOIN wr b ON b.id = a.id + 1 WHERE b IS NULL")
            .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
