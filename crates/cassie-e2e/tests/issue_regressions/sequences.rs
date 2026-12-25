//! Open issues about sequences: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2215.
#[test]
fn should_find_the_sequence_of_a_table_whose_name_has_capitals() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Tab" (id SERIAL PRIMARY KEY, n INT)"#,
        r#"CREATE TABLE t ("Mixed" SERIAL)"#,
    ]);
    let script = [
        sql(r#"SELECT pg_get_serial_sequence('"Tab"', 'id')"#).returns(&[r#"public."Tab_id_seq""#]),
        sql(r#"SELECT setval(pg_get_serial_sequence('"Tab"', 'id'), 10)"#).returns(&["10"]),
        sql(r#"INSERT INTO "Tab" (n) VALUES (1) RETURNING id"#).returns(&["11"]),
        sql(r#"SELECT relname FROM pg_class WHERE relkind = 'S' ORDER BY relname COLLATE "C""#)
            .returns(&["Tab_id_seq", "t_Mixed_seq"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2335.
#[test]
fn should_change_a_sequence_in_a_transaction() {
    // Arrange
    let mut database = Database::with(&["CREATE SEQUENCE q"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("ALTER SEQUENCE q INCREMENT BY 2").completes("ALTER SEQUENCE"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT nextval('q')").returns(&["1"]),
        sql("SELECT nextval('q')").returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2335.
#[test]
fn should_drop_a_sequence_with_a_quoted_name_by_cascade() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE SEQUENCE "Seq""#]);
    let script = [
        sql(r#"DROP SEQUENCE "Seq" CASCADE"#).completes("DROP SEQUENCE"),
        sql("SELECT count(*) FROM pg_class WHERE relkind = 'S'").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2386.
#[test]
fn should_refuse_to_drop_a_sequence_that_a_column_uses() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE sn (id SERIAL PRIMARY KEY, v INT)"]);
    let script = [
        sql("DROP SEQUENCE sn_id_seq").fails("2BP01"),
        sql("INSERT INTO sn (v) VALUES (1)").completes("INSERT 0 1"),
        sql("DROP SEQUENCE sn_id_seq CASCADE").completes("DROP SEQUENCE"),
        sql("INSERT INTO sn (id, v) VALUES (2, 2)").completes("INSERT 0 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2386.
#[test]
fn should_refuse_to_drop_a_table_that_a_foreign_key_uses() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE q (id INT PRIMARY KEY)",
        "CREATE TABLE e (b INT REFERENCES q(id))",
    ]);
    let statement = sql("DROP TABLE q").fails("2BP01");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2570.
#[test]
fn should_draw_nextval_only_for_the_rows_that_limit_returns() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)",
        "CREATE SEQUENCE s1",
    ]);
    let script = [
        sql("SELECT id, nextval('s1') FROM t ORDER BY n DESC LIMIT 1").returns(&["3|1"]),
        sql("SELECT currval('s1')").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2594.
#[test]
fn should_rename_a_sequence() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE sq",
        "CREATE TABLE sq_oid_before (old_oid BIGINT)",
        "INSERT INTO sq_oid_before SELECT oid::BIGINT FROM pg_class \
         WHERE relkind = 'S' AND relname = 'sq'",
    ]);
    let script = [
        sql("ALTER SEQUENCE sq RENAME TO sq2").completes("ALTER SEQUENCE"),
        sql("SELECT nextval('sq2')").returns(&["1"]),
        sql(
            "SELECT c.oid::BIGINT = b.old_oid FROM pg_class c, sq_oid_before b \
             WHERE c.relkind = 'S' AND c.relname = 'sq2'",
        )
        .returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2594.
#[test]
fn should_select_atomic_implicit_ddl_for_sequence_rename_and_ownership() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE sequence_owner (id INT PRIMARY KEY)",
        "CREATE SEQUENCE sequence_owned",
    ]);
    let script = [
        sql("ALTER SEQUENCE sequence_owned OWNED BY sequence_owner.id").completes("ALTER SEQUENCE"),
        sql("ALTER SEQUENCE sequence_owned RENAME TO sequence_renamed").completes("ALTER SEQUENCE"),
        sql("SELECT nextval('sequence_renamed')").returns(&["1"]),
        sql("SELECT count(*) FROM pg_class WHERE relkind = 'S' AND relname = 'sequence_renamed'")
            .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2594.
#[test]
fn should_keep_the_sequence_name_of_a_renamed_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (id SERIAL PRIMARY KEY)",
        "ALTER TABLE s RENAME TO s2",
    ]);
    let script = [
        sql("SELECT relname FROM pg_class WHERE relkind = 'S' AND relname LIKE 's%id_seq'")
            .returns(&["s_id_seq"]),
        sql("ALTER TABLE s_id_seq RENAME TO s2_id_seq").completes("ALTER TABLE"),
        sql("SELECT relname FROM pg_class WHERE relkind = 'S' AND relname LIKE 's%id_seq'")
            .returns(&["s2_id_seq"]),
        sql("INSERT INTO s2 DEFAULT VALUES RETURNING id").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
