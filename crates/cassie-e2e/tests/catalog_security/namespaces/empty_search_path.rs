//! A search path that names no existing schema.

use crate::support_sql_script::{on, sql, Database};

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

/// Refs #2778.
#[test]
fn should_not_share_cached_results_of_an_empty_path_with_the_default_path() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE q (a INT)", "INSERT INTO q VALUES (1)"]);
    let unnamed = "SELECT a FROM public.q WHERE current_schema() IS NULL";
    let shown = "SELECT 'public.q'::regclass::text, count(*) FROM public.q";
    let script = [
        on("empty", "SELECT set_config('search_path', '', false)").succeeds(),
        on("empty", unnamed).returns(&["1"]),
        sql(unnamed).returns(&[]),
        sql(shown).returns(&["q|1"]),
        on("empty", shown).returns(&["public.q|1"]),
        on("empty", "CREATE EXTENSION vector").fails("3F000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2778.
#[test]
fn should_keep_reading_the_source_that_a_projection_was_created_with() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "INSERT INTO t VALUES (1, 1)",
        "CREATE TEMP TABLE other (a INT)",
        "INSERT INTO other VALUES (1)",
        "SET search_path TO s1, public",
        "CREATE MATERIALIZED PROJECTION public.p AS SELECT id, a FROM t",
        "CREATE TEMP TABLE t (id INT, a INT)",
        "INSERT INTO t VALUES (9, 99)",
        "CREATE TABLE s1.t (id INT PRIMARY KEY, a INT)",
        "INSERT INTO s1.t VALUES (5, 500)",
    ]);
    let script = ["first", "a"].map(|session| {
        [
            on(session, "REFRESH MATERIALIZED PROJECTION public.p").succeeds(),
            on(session, "SELECT id, a FROM public.p").returns(&["1|1"]),
        ]
    });

    // Act
    let differences = database.differences(&script.concat());

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2790.
#[test]
fn should_keep_a_stored_view_on_a_system_relation_after_shadowing() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA system_shadow",
        "SET search_path TO system_shadow, pg_catalog, public",
        "CREATE VIEW public.pinned_type AS \
         SELECT typname FROM pg_type WHERE typname = 'int4'",
        "CREATE TABLE system_shadow.pg_type (typname TEXT)",
        "INSERT INTO system_shadow.pg_type VALUES ('shadow')",
    ]);
    let script = [
        sql("SELECT typname FROM pg_type WHERE typname = 'shadow'").returns(&["shadow"]),
        sql("SELECT typname FROM public.pinned_type").returns(&["int4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2790.
#[test]
fn should_not_find_a_system_view_when_dropping_a_shadow_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA system_shadow",
        "SET search_path TO system_shadow, pg_catalog, public",
        "CREATE VIEW public.pinned_type AS \
         SELECT typname FROM pg_type WHERE typname = 'int4'",
        "CREATE TABLE system_shadow.pg_type (typname TEXT)",
        "INSERT INTO system_shadow.pg_type VALUES ('shadow')",
    ]);
    let script = [
        sql("ALTER TABLE system_shadow.pg_type DROP COLUMN typname").succeeds(),
        sql("SELECT typname FROM public.pinned_type").returns(&["int4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2778.
#[test]
fn should_rename_only_the_exact_schema_in_a_stored_path() {
    // Arrange
    let mut setup = vec!["SET search_path TO public".to_owned()];
    for (schema, added) in [("s1", 100), ("\"S1\"", 5000)] {
        setup.push(format!("CREATE SCHEMA {schema}"));
        setup.push(format!(
            "CREATE FUNCTION {schema}.h(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE AS 'SELECT x + {added}'"
        ));
    }
    setup.extend(
        [
            "CREATE TABLE t (a INT)",
            "INSERT INTO t VALUES (1)",
            "SET search_path TO \"S1\", public",
            "CREATE MATERIALIZED VIEW public.m AS SELECT h(a) AS h FROM t",
            "CREATE VIEW public.v AS SELECT h(a) AS h FROM t",
        ]
        .map(str::to_owned),
    );
    let mut database = Database::with(&setup.iter().map(String::as_str).collect::<Vec<_>>());
    let script = [
        sql("ALTER SCHEMA s1 RENAME TO s2").succeeds(),
        sql("REFRESH MATERIALIZED VIEW public.m").succeeds(),
        sql("SELECT m.h, v.h FROM public.m, public.v").returns(&["5001|5001"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2778.
#[test]
fn should_refresh_a_stored_query_from_the_tables_it_was_created_with() {
    // Arrange
    let queries = [
        "WITH t AS (SELECT id, a * 100 AS a FROM t) SELECT id, a FROM t",
        "SELECT x.id, x.a * 100 AS a FROM u, t x WHERE x.id = u.id",
        "SELECT t.id, t.a * 100 AS a FROM (t JOIN u ON t.id = u.id)",
        "SELECT id, a * 100 AS a FROM t WHERE extract(year FROM t) = 2020",
        "SELECT id, a * 100 AS a FROM t WHERE a IS NOT DISTINCT FROM a",
        "SELECT id, a * 100 AS a FROM public.t WHERE EXISTS (SELECT 1 FROM t, u)",
    ];
    let kinds = ["MATERIALIZED VIEW", "MATERIALIZED PROJECTION"];
    let mut differences = String::new();

    // Act
    for (query, kind) in queries
        .iter()
        .flat_map(|query| kinds.map(|kind| (query, kind)))
    {
        let mut database = Database::with(&[
            "CREATE SCHEMA s1",
            "CREATE TABLE t (id INT PRIMARY KEY, a INT, t DATE)",
            "CREATE TABLE u (id INT PRIMARY KEY)",
            "INSERT INTO t VALUES (1, 1, '2020-05-07')",
            "INSERT INTO u VALUES (1)",
        ]);
        differences += &database.differences(&[
            sql("SET search_path TO s1, public").succeeds(),
            sql(&format!("CREATE {kind} public.stored AS {query}")).succeeds(),
            sql("SELECT id, a FROM stored").returns(&["1|100"]),
            sql("CREATE TABLE s1.t (id INT PRIMARY KEY, a INT, t DATE)").succeeds(),
            sql("INSERT INTO s1.t VALUES (1, 777, '2020-05-07')").succeeds(),
            sql("UPDATE public.t SET a = 2").succeeds(),
            sql(&format!("REFRESH {kind} stored")).succeeds(),
            sql("SELECT id, a FROM stored").returns(&["1|200"]),
        ]);
    }

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// A change of a table either reaches the stored query of a materialized view
/// or is refused; the view never changes its meaning.
///
/// Refs #2778.
#[test]
fn should_keep_the_meaning_of_a_stored_query_when_its_table_changes() {
    // Arrange
    let queries = [
        "WITH t AS (SELECT id, a * 100 AS a FROM t) SELECT id, a FROM t",
        "WITH t AS (SELECT id, a * 100 AS a FROM public.t) SELECT id, a FROM t",
        "SELECT x.id, x.a * 100 AS a FROM u, t x WHERE x.id = u.id",
        "SELECT t.id, t.a * 100 AS a FROM (t JOIN u ON t.id = u.id)",
        "SELECT id, a * 100 AS a FROM t",
    ];
    let changes = [
        "ALTER TABLE public.t RENAME TO t2",
        "ALTER TABLE public.t SET SCHEMA s2",
        "ALTER TABLE public.t RENAME COLUMN a TO b",
        "ALTER TABLE public.t DROP COLUMN a",
    ];
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE SCHEMA s2",
        "CREATE TABLE u (id INT PRIMARY KEY)",
        "INSERT INTO u VALUES (1)",
    ]);
    let mut wrong = Vec::new();

    // Act
    for (query, change) in queries
        .iter()
        .flat_map(|query| changes.map(|change| (query, change)))
    {
        for (kind, path, newer) in [
            ("VIEW", "public", false),
            ("VIEW", "s1, public", false),
            ("VIEW", "s1, public", true),
            ("MATERIALIZED VIEW", "public", false),
            ("MATERIALIZED VIEW", "s1, public", false),
            ("MATERIALIZED VIEW", "s1, public", true),
        ] {
            let mut differences = database.differences(&[
                sql("CREATE TABLE public.t (id INT PRIMARY KEY, a INT)").succeeds(),
                sql("INSERT INTO public.t VALUES (1, 2)").succeeds(),
                sql(&format!("SET search_path TO {path}")).succeeds(),
                sql(&format!("CREATE {kind} public.stored AS {query}")).succeeds(),
            ]);
            if newer {
                differences += &database.differences(&[
                    sql("CREATE TABLE s1.t (id INT PRIMARY KEY, a INT)").succeeds(),
                    sql("INSERT INTO s1.t VALUES (1, 777)").succeeds(),
                ]);
            }
            let refused = database.differences(&[sql(change).succeeds()]);
            if !refused.is_empty() && !refused.contains("2BP01") {
                differences += &refused;
            }
            if kind == "MATERIALIZED VIEW" {
                differences +=
                    &database.differences(&[sql("REFRESH MATERIALIZED VIEW stored").succeeds()]);
            }
            differences +=
                &database.differences(&[sql("SELECT id, a FROM stored").returns(&["1|200"])]);
            differences += &database.differences(&[
                sql(&format!("DROP {kind} public.stored")).succeeds(),
                sql("DROP TABLE IF EXISTS public.t, public.t2, s1.t, s2.t").succeeds(),
            ]);
            if !differences.is_empty() {
                wrong.push(format!(
                    "{kind} {query} | {path} newer={newer} | {change}: {differences}"
                ));
            }
        }
    }

    // Assert
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Refs #2778.
#[test]
fn should_tell_two_sources_of_the_same_name_apart_when_a_column_changes() {
    // Arrange
    let queries = [
        "SELECT t.a FROM a0.t y, t WHERE t.id = y.id",
        "SELECT t.a FROM t, a0.t y WHERE t.id = y.id",
        "SELECT t.a FROM a0.t y JOIN t ON t.id = y.id",
        "SELECT t.a FROM t WHERE EXISTS (SELECT 1 FROM a0.t WHERE t.a = 50)",
        "SELECT t.a FROM t WHERE 50 = (SELECT t.a FROM a0.t)",
        "SELECT y.a - 49 AS a FROM a0.t y, t WHERE t.id = y.id",
    ];
    let changes = [
        "ALTER TABLE a0.t RENAME COLUMN a TO c",
        "ALTER TABLE public.t RENAME COLUMN a TO c",
        "ALTER TABLE a0.t DROP COLUMN a",
        "ALTER TABLE public.t DROP COLUMN a",
    ];
    let mut wrong = Vec::new();

    // Act
    for (query, change) in queries
        .iter()
        .flat_map(|query| changes.map(|change| (query, change)))
    {
        // The other table has a column `c`, which a wrong rewrite would read.
        let [public, other] = if change.contains("a0.t") {
            [", c INT DEFAULT 71", ""]
        } else {
            ["", ", c INT DEFAULT 71"]
        };
        let mut database = Database::with(&[
            "CREATE SCHEMA a0",
            &format!("CREATE TABLE public.t (id INT PRIMARY KEY, a INT{public})"),
            &format!("CREATE TABLE a0.t (id INT PRIMARY KEY, a INT{other})"),
            "INSERT INTO public.t (id, a) VALUES (1, 1)",
            "INSERT INTO a0.t (id, a) VALUES (1, 50)",
            &format!("CREATE MATERIALIZED VIEW m AS {query}"),
        ]);
        let mut differences = String::new();
        let refused = database.differences(&[sql(change).succeeds()]);
        if !refused.is_empty() && !refused.contains("2BP01") {
            differences += &refused;
        }
        differences += &database.differences(&[
            sql("REFRESH MATERIALIZED VIEW m").succeeds(),
            sql("SELECT a FROM m").returns(&["1"]),
        ]);
        if !differences.is_empty() {
            wrong.push(format!("{query} | {change}: {differences}"));
        }
    }

    // Assert
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Refs #2790.
#[test]
fn should_read_the_tables_that_a_view_was_created_with() {
    // Arrange
    let queries = [
        "SELECT a FROM t",
        "WITH t AS (SELECT a FROM t) SELECT a FROM t",
        "SELECT x.a FROM u, t x",
        "SELECT t.a FROM (t CROSS JOIN u)",
        "SELECT (SELECT a FROM t) AS a",
        "SELECT 2 AS a FROM u WHERE EXISTS (SELECT 1 FROM t WHERE a = 2)",
        "SELECT 2 AS a FROM u WHERE 2 IN (SELECT a FROM t)",
        "SELECT d.a FROM u, LATERAL (SELECT a FROM t WHERE t.id = u.id) d",
        "SELECT a FROM t UNION SELECT a FROM t",
        "SELECT a FROM inner_view",
        "SELECT max(a) AS a FROM t HAVING max(a) = (SELECT max(a) FROM t)",
    ];
    let setup = [
        "CREATE SCHEMA s1",
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "CREATE TABLE u (id INT PRIMARY KEY)",
        "INSERT INTO t VALUES (1, 2)",
        "INSERT INTO u VALUES (1)",
    ];
    let mut differences = String::new();

    // Act
    let mut database = Database::with(&setup);
    let mut script = vec![
        sql("SET search_path TO s1, public").succeeds(),
        sql("CREATE VIEW public.inner_view AS SELECT a FROM t").succeeds(),
    ];
    for (number, query) in queries.iter().enumerate() {
        script.push(sql(&format!("CREATE VIEW public.v{number} AS {query}")).succeeds());
    }
    for newer in [
        "CREATE TABLE s1.t (id INT PRIMARY KEY, a INT)",
        "INSERT INTO s1.t VALUES (1, 777), (2, 778)",
        "CREATE VIEW s1.inner_view AS SELECT 999 AS a",
    ] {
        script.push(sql(newer).succeeds());
    }
    let all_read = |script: &mut Vec<_>| {
        for number in 0..queries.len() {
            script.push(sql(&format!("SELECT a FROM public.v{number}")).returns(&["2"]));
        }
    };
    all_read(&mut script);
    script.push(sql("SET search_path TO public").succeeds());
    all_read(&mut script);
    // A cached result follows the table that the view reads.
    script.push(sql("UPDATE public.t SET a = 3").succeeds());
    script.push(sql("SELECT a FROM public.v0").returns(&["3"]));
    script.push(sql("UPDATE public.t SET a = 2").succeeds());
    script.push(sql("ALTER SCHEMA s1 RENAME TO s2").succeeds());
    all_read(&mut script);
    script.push(sql("DROP TABLE public.t").fails("2BP01"));
    script.push(sql("DROP TABLE s2.t").succeeds());
    script.push(sql("DROP VIEW s2.inner_view").succeeds());
    differences += &database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2790.
#[test]
fn should_drop_only_the_views_that_read_a_view_of_the_domain() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE DOMAIN d AS INT",
        "CREATE TABLE s1.kept AS SELECT 1 AS a",
        "CREATE VIEW s1.v AS SELECT a FROM s1.kept",
        "SET search_path TO s1, public",
        "CREATE VIEW public.reader AS SELECT a FROM v",
        "CREATE VIEW public.v AS SELECT 1::public.d AS a",
        "CREATE VIEW public.dependent AS SELECT a FROM public.v",
    ]);
    let script = [
        sql("DROP DOMAIN public.d CASCADE").succeeds(),
        sql("SELECT a FROM public.reader").returns(&["1"]),
        sql("SELECT a FROM s1.v").returns(&["1"]),
        sql("SELECT a FROM public.dependent").fails("42P01"),
        sql("SELECT a FROM public.v").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2790.
#[test]
fn should_refuse_only_a_view_that_would_read_itself() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE TABLE s1.v AS SELECT 1 AS a",
        "CREATE TABLE public.base AS SELECT 2 AS a",
        "CREATE VIEW public.v AS SELECT a FROM public.base",
        "SET search_path TO s1, public",
        "CREATE VIEW public.w AS SELECT a FROM v",
        "SET search_path TO public",
    ]);
    let script = [
        sql("CREATE OR REPLACE VIEW public.v AS SELECT a FROM public.w").succeeds(),
        sql("SELECT a FROM public.v").returns(&["1"]),
        sql("CREATE OR REPLACE VIEW public.w AS SELECT a FROM public.v").fails("42P17"),
        sql("SELECT a FROM public.w").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2790. The relations of a view say nothing about the tables that a function of
/// the view reads, nor about a system relation that the view reads by the same name.
#[test]
fn should_resolve_other_names_in_a_stored_query_as_before() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE TABLE t AS SELECT 10 AS a",
        "CREATE TABLE app.t AS SELECT 99 AS a",
        "CREATE TABLE app.conf AS SELECT 5 AS a",
        "CREATE TABLE app.pg_type AS SELECT 'mine' AS typname",
        "CREATE FUNCTION f() RETURNS INT LANGUAGE sql AS '(SELECT max(a) FROM t)'",
        "CREATE FUNCTION g() RETURNS INT LANGUAGE sql AS '(SELECT max(a) FROM cfg)'",
        "CREATE TABLE cfg AS SELECT 1 AS a",
        "CREATE VIEW called AS SELECT a, f() AS f FROM app.t",
        "CREATE VIEW renamed AS SELECT a, g() AS g FROM app.conf",
        "CREATE VIEW system AS SELECT n.typname, p.typname AS mine \
         FROM pg_type n, app.pg_type p WHERE n.typname = 'int4'",
    ]);
    let script = [
        sql("SELECT * FROM called").returns(&["99|10"]),
        sql("SELECT * FROM system").returns(&["int4|mine"]),
        sql("ALTER TABLE app.conf RENAME TO cfg").succeeds(),
        sql("SELECT * FROM renamed").returns(&["5|1"]),
        sql("SET search_path TO app, public").succeeds(),
        sql("CREATE VIEW public.both AS SELECT a, f() AS f FROM public.t").succeeds(),
        sql("SELECT * FROM public.both").returns(&["10|99"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
