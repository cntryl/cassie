//! Open issues about statements that drivers, frameworks and tools send: each
//! test shows the right answers.

use crate::support_sql_script::{sql, Database};

const EF_HISTORY: &str = r#"DO $EFHistory$ BEGIN
  IF pg_catalog.to_regclass('"__EFMigrationsHistory"') IS NULL THEN
    BEGIN
      CREATE TABLE IF NOT EXISTS "__EFMigrationsHistory" ("MigrationId" character varying(150) NOT NULL, "ProductVersion" character varying(32) NOT NULL, CONSTRAINT "PK___EFMigrationsHistory" PRIMARY KEY ("MigrationId"));
    EXCEPTION WHEN duplicate_schema OR duplicate_table OR duplicate_object OR unique_violation THEN NULL;
    END;
    PERFORM 1 FROM pg_catalog.pg_class LIMIT 1;
  END IF;
END $EFHistory$"#;

/// Refs #2475. The issue allows a refusal with `0A000`.
#[test]
fn should_run_or_clearly_refuse_row_locking_clauses() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE fu (id INT PRIMARY KEY, v INT)",
        "INSERT INTO fu VALUES (1, 2)",
    ]);
    let script = [
        "SELECT id FROM fu FOR UPDATE",
        "SELECT id FROM fu WHERE id = 1 FOR UPDATE",
        "SELECT id FROM fu ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED",
        "SELECT id FROM fu FOR SHARE",
        "SELECT id FROM fu FOR NO KEY UPDATE NOWAIT",
        "SELECT id FROM fu FOR KEY SHARE",
    ]
    .map(|statement| sql(statement).returns(&["1"]).or_fails("0A000"));
    let bound = sql("SELECT id FROM fu WHERE id = $1 FOR UPDATE")
        .bind(&["1"])
        .returns(&["1"])
        .or_fails("0A000");

    // Act
    let mut differences = database.differences(&script);
    differences.push_str(&database.differences(&[bound]));

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2476.
#[test]
fn should_accept_the_session_settings_that_drivers_use() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .completes("SET"),
        sql("SHOW max_identifier_length").returns(&["63"]),
        sql("SELECT current_setting('max_identifier_length')").returns(&["63"]),
        sql("SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .completes("SET"),
        sql("BEGIN").completes("BEGIN"),
        sql("SHOW transaction_isolation").returns(&["repeatable read"]),
        sql("COMMIT").completes("COMMIT"),
        // Cassie does not run this level.
        sql("SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL SERIALIZABLE")
            .fails("0A000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2515.
#[test]
fn should_reset_a_connection_as_an_asyncpg_pool_does() {
    // Arrange
    let mut database = Database::with(&[]);
    let reset = "SELECT pg_advisory_unlock_all(); CLOSE ALL; UNLISTEN *; RESET ALL;";
    let script = [
        sql("SELECT pg_advisory_unlock_all()").returns(&[""]),
        sql("UNLISTEN *").completes("UNLISTEN"),
        sql(reset).succeeds(),
        sql(reset).succeeds(),
        sql("SELECT 1").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2531.
#[test]
fn should_run_schema_statements_that_arrive_in_one_message() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE m1 (a INT); CREATE TABLE m2 (a INT)")
            .completes("CREATE TABLE")
            .completes("CREATE TABLE"),
        sql("CREATE TABLE m3 (a INT); INSERT INTO m3 VALUES (1); SELECT * FROM m3")
            .completes("CREATE TABLE")
            .completes("INSERT 0 1")
            .returns(&["1"]),
        sql("BEGIN; CREATE TABLE m4 (a INT); CREATE TABLE m5 (a INT); COMMIT")
            .completes("BEGIN")
            .completes("CREATE TABLE")
            .completes("CREATE TABLE")
            .completes("COMMIT"),
        sql("DROP TABLE IF EXISTS m9; CREATE TABLE m9 (a INT)")
            .completes("DROP TABLE")
            .completes("CREATE TABLE"),
        sql("ALTER TABLE m1 ADD COLUMN z INT; CREATE INDEX di ON m1 (z)")
            .completes("ALTER TABLE")
            .completes("CREATE INDEX"),
        sql("SELECT count(*) FROM m4, m5, m9").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2531.
#[test]
fn should_undo_the_schema_statements_of_a_message_that_fails() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE m8 (a INT); SELECT 1/0; CREATE TABLE m10 (a INT)")
            .completes("CREATE TABLE")
            .fails("22012"),
        sql("CREATE TABLE m6 (a INT); CREATE DATABASE other")
            .completes("CREATE TABLE")
            .fails("25001"),
        sql("SELECT count(*) FROM pg_class WHERE relname IN ('m6', 'm8', 'm10')").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2547.
#[test]
fn should_lock_a_table_in_access_share_mode() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE a (id INT)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("LOCK TABLE a IN ACCESS SHARE MODE").completes("LOCK TABLE"),
        on_b_insert(),
        sql("COMMIT").completes("COMMIT"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// A writer is not blocked by an `ACCESS SHARE` lock.
fn on_b_insert() -> crate::support_sql_script::Step {
    crate::support_sql_script::on("b", "INSERT INTO a VALUES (1)").completes("INSERT 0 1")
}

/// Refs #2552.
#[test]
fn should_run_the_statements_of_an_ef_core_migration() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(EF_HISTORY).completes("DO"),
        sql(EF_HISTORY).completes("DO"),
        sql("BEGIN").completes("BEGIN"),
        sql(r#"LOCK TABLE "__EFMigrationsHistory" IN ACCESS EXCLUSIVE MODE"#)
            .completes("LOCK TABLE"),
        sql("COMMIT").completes("COMMIT"),
        sql(r#"SELECT count(*) FROM "__EFMigrationsHistory""#).returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2555.
#[test]
fn should_accept_rows_from_around_a_function_in_from() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE m (id INT PRIMARY KEY, meta JSONB)",
        r#"INSERT INTO m VALUES (1, '{"Keys":[{"K":"a"}]}')"#,
    ]);
    let script = [
        sql(r#"SELECT count(*) FROM m b WHERE EXISTS (SELECT 1 FROM ROWS FROM (jsonb_to_recordset(b.meta -> 'Keys') AS ("K" text)) WITH ORDINALITY AS k WHERE k."K" = 'a')"#)
            .returns(&["1"]),
        sql(r#"SELECT k."K", k.ordinality FROM m b, ROWS FROM (jsonb_to_recordset(b.meta -> 'Keys') AS ("K" text)) WITH ORDINALITY AS k"#)
            .returns(&["a|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2555.
#[test]
fn should_accept_rows_from_around_a_function_without_definitions() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT * FROM ROWS FROM (generate_series(1,2)) WITH ORDINALITY AS g(a, b)")
            .returns(&["1|1", "2|2"]),
        sql("SELECT a.x FROM ROWS FROM (unnest(ARRAY[3,4])) AS a(x)").returns(&["3", "4"]),
        // Cassie does not join the rows of several functions.
        sql("SELECT * FROM ROWS FROM (generate_series(1,2), generate_series(1,3))").fails("0A000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
