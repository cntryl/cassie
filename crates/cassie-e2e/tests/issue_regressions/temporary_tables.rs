//! Open issue about temporary tables: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database};

/// Refs #2585.
#[test]
fn should_load_a_batch_through_a_temporary_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (id INT PRIMARY KEY, a INT)",
        "INSERT INTO target VALUES (1, 1)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("CREATE TEMP TABLE staging (LIKE target) ON COMMIT DROP").completes("CREATE TABLE"),
        sql("COPY staging FROM STDIN")
            .copy_input("1\t10\n2\t20\n")
            .completes("COPY 2"),
        sql("INSERT INTO target SELECT * FROM staging ON CONFLICT (id) DO UPDATE SET a = EXCLUDED.a")
            .completes("INSERT 0 2"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT * FROM target ORDER BY id").returns(&["1|10", "2|20"]),
        sql("SELECT * FROM staging").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2585.
#[test]
fn should_create_temporary_tables_in_each_form() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TEMP TABLE t1 (i INT)").completes("CREATE TABLE"),
        sql("CREATE TEMPORARY TABLE t2 AS SELECT 1 AS i").completes("SELECT 1"),
        sql("CREATE TEMP TABLE IF NOT EXISTS t1 (i INT)").completes("CREATE TABLE"),
        sql("CREATE TEMPORARY TABLE d_base_id_tmp (id INT NOT NULL, PRIMARY KEY(id))")
            .completes("CREATE TABLE"),
        sql("CREATE TEMP TABLE pr (i INT) ON COMMIT PRESERVE ROWS").completes("CREATE TABLE"),
        sql("CREATE TEMP TABLE dr (i INT) ON COMMIT DELETE ROWS").completes("CREATE TABLE"),
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO pr VALUES (1)").completes("INSERT 0 1"),
        sql("INSERT INTO dr VALUES (1)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT (SELECT count(*) FROM pr), (SELECT count(*) FROM dr)").returns(&["1|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2585.
#[test]
fn should_show_a_temporary_table_to_its_session_only() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (id INT)",
        "INSERT INTO target VALUES (1), (2)",
    ]);
    let script = [
        sql("CREATE TEMP TABLE target (id INT)").completes("CREATE TABLE"),
        sql("SELECT count(*) FROM target").returns(&["0"]),
        on("b", "SELECT count(*) FROM target").returns(&["2"]),
        on("b", "CREATE TEMP TABLE target (id INT)").completes("CREATE TABLE"),
        on("b", "INSERT INTO target VALUES (7)").completes("INSERT 0 1"),
        sql("INSERT INTO target VALUES (8)").completes("INSERT 0 1"),
        sql("SELECT id FROM target").returns(&["8"]),
        on("b", "SELECT id FROM target").returns(&["7"]),
        sql("DROP TABLE target").completes("DROP TABLE"),
        sql("SELECT count(*) FROM target").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2585.
#[test]
fn should_write_index_join_as_well_as_roll_back_a_temporary_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (id INT PRIMARY KEY, a INT)",
        "INSERT INTO target VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("CREATE TEMP TABLE t1 (i INT)").completes("CREATE TABLE"),
        sql("CREATE INDEX t1_i ON t1 (i)").completes("CREATE INDEX"),
        sql("INSERT INTO t1 VALUES (1), (2)").completes("INSERT 0 2"),
        sql("UPDATE t1 SET i = 3 WHERE i = 2").completes("UPDATE 1"),
        sql("DELETE FROM t1 WHERE i = 1").completes("DELETE 1"),
        sql("MERGE INTO t1 USING target s ON t1.i = s.id WHEN NOT MATCHED THEN INSERT VALUES (s.id)")
            .completes("MERGE 2"),
        sql("SELECT t1.i, target.a FROM t1 JOIN target ON t1.i = target.id ORDER BY 1")
            .returns(&["1|10", "2|20"]),
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t1 VALUES (9)").completes("INSERT 0 1"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT i FROM t1 ORDER BY i").returns(&["1", "2", "3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
