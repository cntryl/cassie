//! A search path that names no existing schema.

use crate::support_sql_script::{sql, Database};

/// Refs #2778.
#[test]
fn should_find_only_qualified_names_with_an_empty_search_path() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (a INT)",
        "INSERT INTO t VALUES (7)",
        "CREATE FUNCTION f() RETURNS INT LANGUAGE SQL AS 'SELECT 1'",
        "CREATE TYPE mood AS ENUM ('ok')",
        "PREPARE bare AS SELECT a FROM t",
    ]);
    let mut script = vec![sql("EXECUTE bare").returns(&["7"])];
    for path in ["SET search_path TO ''", "SET search_path TO missing"] {
        script.extend([
            sql(path).succeeds(),
            sql("SELECT current_schema(), current_schemas(true), current_schemas(false)")
                .returns(&["NULL|{pg_catalog}|{}"]),
            sql("SELECT 'public.t'::regclass, to_regclass('t'), 'public.mood'::regtype")
                .returns(&["public.t|NULL|public.mood"]),
            sql("SELECT a FROM public.t").returns(&["7"]),
            sql("SELECT a FROM t").fails("42P01"),
            sql("EXECUTE bare").fails("42P01"),
            sql("INSERT INTO t VALUES (1)").fails("42P01"),
            sql("DROP TABLE t").fails("42P01"),
            sql("SELECT public.f()").returns(&["1"]),
            sql("SELECT f()").fails("42883"),
            sql("SELECT 'ok'::public.mood").returns(&["ok"]),
            sql("SELECT 'ok'::mood").fails("42704"),
            sql("SELECT count(*) FROM pg_class WHERE relname = 't'").returns(&["1"]),
        ]);
    }
    script.extend([
        sql("RESET search_path").succeeds(),
        sql("SELECT a FROM t").returns(&["7"]),
    ]);

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2778.
#[test]
fn should_refuse_new_objects_without_a_schema_when_the_path_names_none() {
    // Arrange
    let mut database = Database::with(&["SET search_path TO ''"]);
    let mut script = [
        "CREATE TABLE n (a INT)",
        "CREATE TABLE n AS SELECT 1 AS a",
        "CREATE VIEW n AS SELECT 1 AS a",
        "CREATE MATERIALIZED VIEW n AS SELECT 1 AS a",
        "CREATE SEQUENCE n",
        "CREATE TYPE n AS ENUM ('q')",
        "CREATE TYPE n AS (a INT)",
        "CREATE DOMAIN n AS INT",
        "CREATE FUNCTION n() RETURNS INT LANGUAGE SQL AS 'SELECT 1'",
    ]
    .map(|statement| sql(statement).fails("3F000"))
    .to_vec();
    script.extend([
        sql("CREATE TABLE public.n (a INT)").succeeds(),
        sql("CREATE INDEX n_a ON public.n (a)").succeeds(),
        sql("CREATE VIEW public.v AS SELECT a FROM public.n").succeeds(),
        sql("CREATE TEMP TABLE held (a INT)").succeeds(),
        sql("INSERT INTO held VALUES (3)").succeeds(),
        sql("SELECT a, current_schema() FROM held").returns(&["3|NULL"]),
        sql("SELECT a FROM n").fails("42P01"),
        sql("CREATE TABLE n2 (a INT)").fails("3F000"),
        sql("ALTER TABLE public.n RENAME TO renamed").succeeds(),
        sql("INSERT INTO public.renamed VALUES (5)").succeeds(),
        sql("SELECT a FROM public.v").returns(&["5"]),
        sql("SET search_path TO public").succeeds(),
        sql("SELECT a FROM v").returns(&["5"]),
    ]);

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2778.
#[test]
fn should_show_a_search_path_as_text_that_sets_it_again() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (a INT)"]);
    let script = [
        sql("SHOW search_path").returns(&["public"]),
        sql("SET search_path TO ''").succeeds(),
        sql("SHOW search_path").returns(&[r#""""#]),
        sql("SET search_path = 'public', pg_catalog").succeeds(),
        sql("SHOW search_path").returns(&["public, pg_catalog"]),
        sql("SELECT count(*) FROM t").returns(&["0"]),
        sql("SET search_path TO 'public, other'").succeeds(),
        sql("SHOW search_path").returns(&[r#""public, other""#]),
        sql("SELECT current_schema()").returns(&["NULL"]),
        sql(r#"SET search_path TO "$user", "App", public"#).succeeds(),
        sql("SELECT current_setting('search_path'), current_schema()")
            .returns(&[r#""$user", "App", public|public"#]),
        sql("SELECT set_config('search_path', '', false)").returns(&[""]),
        sql("SHOW search_path").returns(&[""]),
        sql("SELECT count(*) FROM t").fails("42P01"),
        sql("BEGIN").succeeds(),
        sql("SET LOCAL search_path TO public").succeeds(),
        sql("SELECT count(*) FROM t").returns(&["0"]),
        sql("COMMIT").succeeds(),
        sql("SELECT count(*) FROM t").fails("42P01"),
        sql("SET search_path TO DEFAULT").succeeds(),
        sql("SELECT count(*) FROM t").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2778.
#[test]
fn should_refresh_a_materialized_view_with_the_names_it_was_created_with() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE TABLE t (a INT)",
        "CREATE TABLE s1.t (a INT)",
        "INSERT INTO t VALUES (1)",
        "INSERT INTO s1.t VALUES (50)",
        "CREATE FUNCTION h(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE AS 'SELECT x + 1'",
        "CREATE FUNCTION s1.h(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE AS 'SELECT x + 100'",
        "CREATE TYPE mood AS ENUM ('ok')",
        "CREATE TYPE s1.mood AS ENUM ('sad')",
        "CREATE MATERIALIZED VIEW plain AS SELECT h(a) AS b FROM t",
        "SET search_path TO s1, public",
        "CREATE MATERIALIZED VIEW public.m AS SELECT h(a) AS b, 'sad'::mood AS c FROM t",
        "CREATE MATERIALIZED VIEW public.nested AS SELECT a FROM t WHERE a IN (SELECT h(a) - 100 FROM t)",
    ]);
    let refreshed = |path: &str| {
        vec![
            sql(path).succeeds(),
            sql("REFRESH MATERIALIZED VIEW public.plain").succeeds(),
            sql("REFRESH MATERIALIZED VIEW public.m").succeeds(),
            sql("REFRESH MATERIALIZED VIEW public.nested").succeeds(),
            sql("SELECT b FROM public.plain").returns(&["2"]),
            sql("SELECT b, c FROM public.m").returns(&["150|sad"]),
            sql("SELECT a FROM public.nested").returns(&["50"]),
        ]
    };
    let mut script = refreshed("SET search_path TO public");
    script.extend(refreshed("SET search_path TO s1"));
    script.extend(refreshed("SET search_path TO ''"));

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
