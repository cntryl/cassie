//! Open issues about schemas: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2399.
#[test]
fn should_accept_if_exists_for_a_missing_schema() {
    // Arrange
    let mut database = Database::with(&[]);
    let statement = sql("DROP SCHEMA IF EXISTS nosuch")
        .notifies(r#"NOTICE 00000: schema "nosuch" does not exist, skipping"#)
        .completes("DROP SCHEMA");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2399.
#[test]
fn should_drop_a_schema_that_holds_a_materialized_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA sm",
        "CREATE TABLE sm.a (x INT)",
        "CREATE MATERIALIZED VIEW sm.m AS SELECT x FROM sm.a",
    ]);
    let script = [
        sql("DROP SCHEMA sm CASCADE").completes("DROP SCHEMA"),
        sql("SELECT * FROM sm.m").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2354.
#[test]
fn should_read_through_the_current_database_in_joins_subqueries_views_as_well_as_copy() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE TABLE app.t (id INT PRIMARY KEY, w INT)",
        "INSERT INTO app.t VALUES (3, 1)",
    ]);
    let script = [
        sql(r#"SELECT "postgres"."app"."t".w FROM "postgres"."app"."t" JOIN postgres.app.t AS o ON o.id = t.id"#).returns(&["1"]),
        sql("SELECT (SELECT max(w) FROM postgres.app.t)").returns(&["1"]),
        sql("CREATE VIEW postgres.app.vw AS SELECT * FROM postgres.app.t").completes("CREATE VIEW"),
        sql("SELECT id, w FROM postgres.app.vw").returns(&["3|1"]),
        sql("MERGE INTO postgres.app.t USING (SELECT 3 AS id) s ON s.id = t.id WHEN MATCHED THEN UPDATE SET w = 21").completes("MERGE 1"),
        sql("COPY postgres.app.t TO STDOUT").returns(&["3\t21"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2354.
#[test]
fn should_define_as_well_as_drop_relations_through_the_current_database() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA analytics",
        "CREATE TABLE raw (a INT)",
        "INSERT INTO raw VALUES (1)",
    ]);
    let script = [
        sql(r#"CREATE VIEW "postgres"."analytics"."stg" AS (SELECT * FROM "postgres"."public"."raw")"#).completes("CREATE VIEW"),
        sql("SELECT a FROM analytics.stg").returns(&["1"]),
        sql(r#"CREATE TABLE "postgres"."analytics"."fct" AS (SELECT 1 AS a)"#).completes("SELECT 1"),
        sql(r#"ALTER TABLE "postgres"."analytics"."fct" RENAME TO "fct2""#).completes("ALTER TABLE"),
        sql(r#"ALTER TABLE "postgres"."analytics"."fct2" ADD COLUMN b INT"#).completes("ALTER TABLE"),
        sql(r#"TRUNCATE "postgres"."analytics"."fct2""#).completes("TRUNCATE TABLE"),
        sql(r#"DROP TABLE IF EXISTS "postgres"."analytics"."fct2" CASCADE"#).completes("DROP TABLE"),
        sql("CREATE TABLE postgres.analytics.made (a INT)").completes("CREATE TABLE"),
        sql("SELECT count(*) FROM analytics.made").returns(&["0"]),
        sql(r#"SELECT 1 FROM "postgres".information_schema.columns LIMIT 1"#).returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2354.
#[test]
fn should_refuse_another_database_before_a_schema_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE TABLE app.t (id INT PRIMARY KEY, w INT)",
        "INSERT INTO app.t VALUES (3, 1)",
    ]);
    let script = [
        sql("INSERT INTO other.app.t VALUES (9, 9)").fails("0A000"),
        sql("UPDATE other.app.t SET w = 9").fails("0A000"),
        sql("DELETE FROM other.app.t").fails("0A000"),
        sql("MERGE INTO other.app.t USING (SELECT 3 AS id) s ON s.id = t.id WHEN MATCHED THEN DELETE").fails("0A000"),
        sql("SELECT id, w FROM app.t").returns(&["3|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2399.
#[test]
fn should_keep_a_dropped_schema_after_rollback_as_well_as_reuse_its_names() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA sm",
        "CREATE TABLE sm.a (x INT)",
        "INSERT INTO sm.a VALUES (1)",
        "CREATE MATERIALIZED VIEW sm.m AS SELECT x FROM sm.a",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("DROP SCHEMA IF EXISTS nosuch").completes("DROP SCHEMA"),
        sql("DROP SCHEMA sm CASCADE").completes("DROP SCHEMA"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT x FROM sm.m").returns(&["1"]),
        sql("DROP SCHEMA sm CASCADE").completes("DROP SCHEMA"),
        sql("CREATE SCHEMA sm").completes("CREATE SCHEMA"),
        sql("CREATE TABLE sm.a (x INT)").completes("CREATE TABLE"),
        sql("CREATE MATERIALIZED VIEW sm.m AS SELECT x FROM sm.a").succeeds(),
        sql("SELECT count(*) FROM sm.m").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2933.
#[test]
fn should_drop_outside_dependents_with_a_cascaded_schema() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE TABLE s1.t (a INT)",
        "INSERT INTO s1.t VALUES (1)",
        "CREATE VIEW s1.inner_view AS SELECT a FROM s1.t",
        "CREATE SEQUENCE s1.q",
        "CREATE VIEW public.v AS SELECT a FROM s1.t",
        "CREATE VIEW public.over_view AS SELECT a FROM public.v",
        "CREATE VIEW public.over_inner AS SELECT a FROM s1.inner_view",
        "CREATE MATERIALIZED VIEW public.m AS SELECT a FROM s1.t",
        "CREATE TABLE public.kept (id INT, n INT DEFAULT nextval('s1.q'))",
        "CREATE VIEW public.kept_view AS SELECT id, n FROM public.kept",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("DROP SCHEMA s1 CASCADE").completes("DROP SCHEMA"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT a FROM over_view").returns(&["1"]),
        sql("SELECT a FROM over_inner").returns(&["1"]),
        sql("SELECT a FROM m").returns(&["1"]),
        sql("INSERT INTO kept (id) VALUES (1)").completes("INSERT 0 1"),
        sql("DROP SCHEMA s1 CASCADE").completes("DROP SCHEMA"),
        sql("SELECT a FROM v").fails("42P01"),
        sql("SELECT a FROM over_view").fails("42P01"),
        sql("SELECT a FROM over_inner").fails("42P01"),
        sql("SELECT a FROM m").fails("42P01"),
        sql("INSERT INTO kept (id) VALUES (2)").completes("INSERT 0 1"),
        sql("SELECT id, n IS NULL FROM kept_view ORDER BY id").returns(&["1|f", "2|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
