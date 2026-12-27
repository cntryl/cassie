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

/// Refs #2546.
#[test]
fn should_accept_the_default_tablespace_of_a_restore_preamble() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SET default_tablespace = ''").completes("SET"),
        sql("SHOW default_tablespace").returns(&[""]),
        sql("SET default_tablespace = 'elsewhere'").fails("22023"),
        sql("SELECT current_setting('default_tablespace')").returns(&[""]),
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

/// Refs #2531.
#[test]
fn should_run_the_statements_of_a_message_as_one_transaction() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE k (a INT)"]);
    let script = [
        sql("CREATE TYPE mood AS ENUM ('a', 'b'); CREATE TABLE e (m mood); INSERT INTO e VALUES ('b'); SELECT * FROM e")
            .completes("CREATE TYPE")
            .completes("CREATE TABLE")
            .completes("INSERT 0 1")
            .returns(&["b"]),
        sql("INSERT INTO k VALUES (1); CREATE TABLE gone (a INT); INSERT INTO k VALUES ('x')")
            .completes("INSERT 0 1")
            .completes("CREATE TABLE")
            .fails("22P02"),
        sql("CREATE TABLE gone (a INT); CREATE FUNCTION f() RETURNS INT LANGUAGE SQL AS 'SELECT 1'")
            .completes("CREATE TABLE")
            .fails("0A000"),
        sql("CREATE TABLE gone (a INT); SELEC 1").fails("42601"),
        sql("CREATE TABLE gone (a INT); INSERT INTO gone VALUES ('b'::nope)")
            .completes("CREATE TABLE")
            .fails("42704"),
        sql("SELECT (SELECT count(*) FROM k), count(*) FROM pg_class WHERE relname = 'gone'")
            .returns(&["0|0"]),
        sql("CREATE TABLE kept (a INT); COMMIT; SELECT 1/0")
            .completes("CREATE TABLE")
            .completes("COMMIT")
            .fails("22012"),
        sql("SELECT count(*) FROM kept").returns(&["0"]),
        sql("CREATE TABLE open (a INT); BEGIN; INSERT INTO open VALUES (1)")
            .completes("CREATE TABLE")
            .completes("BEGIN")
            .completes("INSERT 0 1"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT count(*) FROM open").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2552.
#[test]
fn should_undo_the_statements_of_a_do_block_that_fails() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (i INT PRIMARY KEY)",
        "INSERT INTO t VALUES (1)",
    ]);
    let script = [
        sql("DO $$ BEGIN CREATE TABLE u (i INT); INSERT INTO t VALUES (2), (1); END $$")
            .fails("23505"),
        sql("SELECT count(*) FROM u").fails("42P01"),
        sql("DO $$ BEGIN INSERT INTO t VALUES (2); INSERT INTO t VALUES (1); EXCEPTION WHEN unique_violation THEN INSERT INTO t VALUES (3); END $$")
            .completes("DO"),
        sql("SELECT i FROM t ORDER BY i").returns(&["1", "3"]),
        sql("BEGIN").completes("BEGIN"),
        sql("DO $$ BEGIN BEGIN PERFORM 1/0; EXCEPTION WHEN data_exception THEN INSERT INTO t VALUES (4); END; IF (SELECT count(*) FROM t) = 3 THEN INSERT INTO t VALUES (5); ELSE PERFORM 1/0; END IF; END $$")
            .completes("DO"),
        sql("SELECT max(i) FROM t").returns(&["5"]),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT max(i) FROM t").returns(&["3"]),
        sql("BEGIN READ ONLY").completes("BEGIN"),
        sql("DO $$ BEGIN INSERT INTO t VALUES (9); END $$").fails("25006"),
        sql("DO $$ BEGIN NULL; END $$").fails("25P02"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("DO $$ DECLARE x INT; BEGIN NULL; END $$").fails("0A000"),
        sql("DO $$ BEGIN SELECT 1; END $$").fails("42601"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2552.
#[test]
fn should_keep_writers_out_of_a_locked_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (i INT PRIMARY KEY)",
        "CREATE TABLE free (i INT)",
    ]);
    let b = |text: &str| crate::support_sql_script::on("b", text);
    let script = [
        b("SET lock_timeout = '60ms'").completes("SET"),
        b("PREPARE put AS INSERT INTO t VALUES (7)").completes("PREPARE"),
        sql("BEGIN").completes("BEGIN"),
        sql("LOCK TABLE t IN ACCESS EXCLUSIVE MODE").completes("LOCK TABLE"),
        sql("INSERT INTO t VALUES (1)").completes("INSERT 0 1"),
        b("INSERT INTO t VALUES (2)").fails("55P03"),
        b("EXECUTE put").fails("55P03"),
        b("WITH w AS (INSERT INTO t VALUES (2) RETURNING i) SELECT * FROM w").fails("55P03"),
        b("ALTER TABLE t ADD COLUMN z INT").fails("55P03"),
        b("TRUNCATE t").fails("55P03"),
        b("COPY t FROM STDIN WITH (FORMAT CSV)")
            .copy_input("3\n")
            .fails("55P03"),
        b("INSERT INTO free VALUES (1)").completes("INSERT 0 1"),
        b("SELECT count(*) FROM t").returns(&["0"]),
        b("BEGIN").completes("BEGIN"),
        b("LOCK TABLE t IN SHARE MODE NOWAIT").fails("55P03"),
        b("ROLLBACK").completes("ROLLBACK"),
        sql("COMMIT").completes("COMMIT"),
        b("EXECUTE put").completes("INSERT 0 1"),
        // A writer keeps the lock from others until its transaction ends.
        b("BEGIN").completes("BEGIN"),
        b("INSERT INTO t VALUES (8)").completes("INSERT 0 1"),
        sql("BEGIN").completes("BEGIN"),
        sql("LOCK t NOWAIT").fails("55P03"),
        sql("ROLLBACK").completes("ROLLBACK"),
        b("ROLLBACK").completes("ROLLBACK"),
        sql("LOCK TABLE t").fails("25P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2665.
#[test]
fn should_show_the_types_of_prepared_parameters() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE TABLE t (id INT, k BIGINT, m mood, f FLOAT[])",
    ]);
    let script = [
        sql("PREPARE a AS SELECT id FROM t WHERE k = $1 AND m = $2").completes("PREPARE"),
        sql("PREPARE b (varchar(9), int) AS SELECT $1, $2 + 1").completes("PREPARE"),
        sql("PREPARE c AS UPDATE t SET f = ARRAY[1.5, $1], k = $2").completes("PREPARE"),
        sql("PREPARE d AS SELECT $1").completes("PREPARE"),
        sql("PREPARE e (unknown) AS SELECT id FROM t WHERE id = $1").completes("PREPARE"),
        sql("SELECT name, parameter_types FROM pg_prepared_statements ORDER BY name").returns(&[
            "a|{bigint,mood}",
            r#"b|{"character varying",integer}"#,
            "c|{numeric,bigint}",
            "d|{text}",
            "e|{integer}",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
