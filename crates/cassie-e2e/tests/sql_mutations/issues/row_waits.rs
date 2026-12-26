//! Open issues about row waits: each test shows the right answers.

use crate::support_sql_script::{answer_of, on, sql, Database};

/// Refs #2119.
#[test]
fn should_finish_a_waiting_upsert_beside_an_unrelated_new_table() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, v INT)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t VALUES (7, 1)").completes("INSERT 0 1"),
        on(
            "b",
            "INSERT INTO t VALUES (7, 5) ON CONFLICT (id) DO UPDATE SET v = excluded.v",
        )
        .waits(),
        on("c", "CREATE TABLE zz (id INT)").completes("CREATE TABLE"),
        sql("ROLLBACK").completes("ROLLBACK"),
        answer_of("b").completes("INSERT 0 1"),
        sql("SELECT id, v FROM t").returns(&["7|5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2119.
#[test]
fn should_finish_a_waiting_insert_of_a_with_query_beside_an_unrelated_new_table() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, v INT)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t VALUES (7, 1)").completes("INSERT 0 1"),
        on(
            "b",
            "WITH x AS (INSERT INTO t VALUES (7, 5) RETURNING v) SELECT v FROM x",
        )
        .waits(),
        on("c", "CREATE TABLE zz (id INT)").completes("CREATE TABLE"),
        sql("ROLLBACK").completes("ROLLBACK"),
        answer_of("b").returns(&["5"]),
        sql("SELECT id, v FROM t").returns(&["7|5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2119.
#[test]
fn should_finish_a_waiting_procedure_call_beside_an_unrelated_new_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        r#"CREATE PROCEDURE p() AS "INSERT INTO t VALUES (7, 5)""#,
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t VALUES (7, 1)").completes("INSERT 0 1"),
        on("b", "CALL p()").waits(),
        on("c", "CREATE TABLE zz (id INT)").completes("CREATE TABLE"),
        sql("ROLLBACK").completes("ROLLBACK"),
        answer_of("b").completes("CALL"),
        sql("SELECT id, v FROM t").returns(&["7|5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2252.
#[test]
fn should_keep_the_statement_snapshot_of_an_upsert_after_a_row_wait() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v INT, t TEXT)",
        "CREATE TABLE note (id INT, w INT, hid INT)",
        "INSERT INTO held VALUES (1, 10, 'a')",
        "INSERT INTO note VALUES (1, 30, 1)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE held SET v = 100 WHERE id = 1").completes("UPDATE 1"),
        sql("INSERT INTO note VALUES (7, 500, 1)").completes("INSERT 0 1"),
        on(
            "b",
            "INSERT INTO held VALUES (1, 5, 'x') ON CONFLICT (id) DO UPDATE SET v = held.v + \
             (SELECT max(w) FROM note WHERE hid = held.id)",
        )
        .waits(),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").completes("INSERT 0 1"),
        sql("SELECT v FROM held").returns(&["130"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2433.
#[test]
fn should_keep_a_waiting_write_beside_a_change_in_another_database() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE DATABASE other",
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE SEQUENCE s",
        "INSERT INTO t VALUES (1, 0)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE t SET v = 1 WHERE id = 1").completes("UPDATE 1"),
        on(
            "b",
            "UPDATE t SET v = v + 1 WHERE id = 1 AND nextval('s') > 0",
        )
        .waits(),
        on("c", "CREATE TABLE x (id INT)")
            .in_database("other")
            .completes("CREATE TABLE"),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").completes("UPDATE 1"),
        sql("SELECT v FROM t").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2439.
#[test]
fn should_draw_the_value_of_a_condition_again_after_a_row_wait() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE q",
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 0)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE held SET v = 1 WHERE id = 1").completes("UPDATE 1"),
        on(
            "b",
            "WITH d AS (DELETE FROM held WHERE id = (SELECT nextval('q')) RETURNING id, v) \
             SELECT * FROM d",
        )
        .waits(),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").returns_nothing(),
        sql("SELECT id, v FROM held").returns(&["1|1"]),
        sql("SELECT nextval('q')").returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2510.
#[test]
fn should_release_row_locks_when_a_transaction_fails() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE t SET v = 11 WHERE id = 1").completes("UPDATE 1"),
        sql("SELECT 1/0").fails("22012"),
        on("b", "UPDATE t SET v = v + 1 WHERE id = 1").completes("UPDATE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2510.
#[test]
fn should_release_key_claims_when_a_transaction_fails() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, v INT)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t VALUES (7, 1)").completes("INSERT 0 1"),
        sql("SELECT 1/0").fails("22012"),
        on("b", "INSERT INTO t VALUES (7, 2)").completes("INSERT 0 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2538.
#[test]
fn should_honor_lock_timeout_while_a_write_waits_for_a_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE lt (id INT PRIMARY KEY, v INT)",
        "INSERT INTO lt VALUES (1, 1)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE lt SET v = 9 WHERE id = 1").completes("UPDATE 1"),
        on("b", "SET lock_timeout = '500ms'").completes("SET"),
        on("b", "SET statement_timeout = '3s'").completes("SET"),
        on("b", "UPDATE lt SET v = 5 WHERE id = 1").fails("55P03"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2538.
#[test]
fn should_honor_lock_timeout_while_a_write_waits_for_a_key() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE lt (id INT PRIMARY KEY, v INT)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO lt VALUES (9, 9)").completes("INSERT 0 1"),
        on("b", "SET lock_timeout = '500ms'").completes("SET"),
        on("b", "SET statement_timeout = '3s'").completes("SET"),
        on("b", "INSERT INTO lt VALUES (9, 1)").fails("55P03"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2433.
#[test]
fn should_end_a_waiting_write_when_its_table_or_sequence_changes() {
    // Arrange
    let setup = [
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE SEQUENCE s",
        "INSERT INTO t VALUES (1, 0)",
    ];
    // A change of the table also fails the commit of the transaction that wrote
    // to it, so that write is not kept.
    let changes = [
        (
            "ALTER TABLE t ADD COLUMN added INT",
            "ALTER TABLE",
            sql("COMMIT").fails("40001"),
            "0",
        ),
        (
            "DROP SEQUENCE s",
            "DROP SEQUENCE",
            sql("COMMIT").completes("COMMIT"),
            "1",
        ),
    ];

    // Act
    let differences: String = changes
        .into_iter()
        .map(|(change, tag, commit, value)| {
            Database::with(&setup).differences(&[
                sql("BEGIN").completes("BEGIN"),
                sql("UPDATE t SET v = 1 WHERE id = 1").completes("UPDATE 1"),
                on(
                    "b",
                    "UPDATE t SET v = v + 1 WHERE id = 1 AND nextval('s') > 0",
                )
                .waits(),
                on("c", change).completes(tag),
                commit,
                answer_of("b").fails("40001").or_fails("42P01"),
                sql("SELECT v FROM t").returns(&[value]),
            ])
        })
        .collect();

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2439.
#[test]
fn should_draw_again_for_an_update_inside_with_after_a_row_wait() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE q",
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 0)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE held SET v = 1 WHERE id = 1").completes("UPDATE 1"),
        on(
            "b",
            "WITH d AS (UPDATE held SET v = 7 WHERE id = (SELECT nextval('q')) RETURNING id, v) \
             SELECT * FROM d",
        )
        .waits(),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").returns_nothing(),
        sql("SELECT id, v FROM held").returns(&["1|1"]),
        on("b", "SELECT currval('q')").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2439.
#[test]
fn should_keep_the_drawn_value_of_a_write_outside_with_after_a_row_wait() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE q",
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 0)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE held SET v = 1 WHERE id = 1").completes("UPDATE 1"),
        on(
            "b",
            "DELETE FROM held WHERE id = (SELECT nextval('q')) RETURNING id, v",
        )
        .waits(),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").returns(&["1|1"]),
        sql("SELECT nextval('q')").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2510.
#[test]
fn should_let_the_other_session_proceed_after_a_deadlock() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE t SET v = 11 WHERE id = 1").completes("UPDATE 1"),
        on("b", "BEGIN").completes("BEGIN"),
        on("b", "UPDATE t SET v = 21 WHERE id = 2").completes("UPDATE 1"),
        sql("UPDATE t SET v = 12 WHERE id = 2").waits(),
        on("b", "UPDATE t SET v = 22 WHERE id = 1").fails("40P01"),
        answer_of("a").completes("UPDATE 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, v FROM t ORDER BY id").returns(&["1|11", "2|12"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2510.
#[test]
fn should_keep_the_claims_made_before_a_savepoint_when_a_statement_fails() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE t SET v = 11 WHERE id = 1").completes("UPDATE 1"),
        sql("SAVEPOINT s").completes("SAVEPOINT"),
        sql("UPDATE t SET v = 21 WHERE id = 2").completes("UPDATE 1"),
        sql("SELECT 1/0").fails("22012"),
        on("b", "UPDATE t SET v = v + 1 WHERE id = 2").completes("UPDATE 1"),
        on("b", "UPDATE t SET v = v + 1 WHERE id = 1").waits(),
        sql("ROLLBACK TO s").completes("ROLLBACK"),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").completes("UPDATE 1"),
        sql("SELECT id, v FROM t ORDER BY id").returns(&["1|12", "2|21"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2510.
#[test]
fn should_release_an_updated_row_after_a_unique_violation() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE t SET v = 11 WHERE id = 1").completes("UPDATE 1"),
        sql("INSERT INTO t VALUES (1, 0)").fails("23505"),
        on("b", "DELETE FROM t WHERE id = 1").completes("DELETE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2538.
#[test]
fn should_leave_the_owner_alone_when_a_lock_timeout_ends_a_wait() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE lt (id INT PRIMARY KEY, v INT)",
        "INSERT INTO lt VALUES (1, 1)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE lt SET v = 9 WHERE id = 1").completes("UPDATE 1"),
        on("b", "SET lock_timeout = '500ms'").completes("SET"),
        on("b", "SET statement_timeout = '3s'").completes("SET"),
        on("b", "UPDATE lt SET v = 5 WHERE id = 1").fails("55P03"),
        sql("COMMIT").completes("COMMIT"),
        on("b", "SELECT v FROM lt").returns(&["9"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2538.
#[test]
fn should_keep_waiting_when_the_lock_timeout_is_zero() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE lt (id INT PRIMARY KEY, v INT)",
        "INSERT INTO lt VALUES (1, 1)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE lt SET v = 9 WHERE id = 1").completes("UPDATE 1"),
        on("b", "SET lock_timeout = 0").completes("SET"),
        on("b", "UPDATE lt SET v = v + 1 WHERE id = 1").waits(),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").completes("UPDATE 1"),
        sql("SELECT v FROM lt").returns(&["10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2510. The writer already waits when the statement fails.
#[test]
fn should_wake_a_writer_that_waits_for_a_row_claimed_after_the_last_savepoint() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE t SET v = 11 WHERE id = 1").completes("UPDATE 1"),
        sql("SAVEPOINT s").completes("SAVEPOINT"),
        sql("UPDATE t SET v = 21 WHERE id = 2").completes("UPDATE 1"),
        on("b", "UPDATE t SET v = v + 1 WHERE id = 2").waits(),
        sql("SELECT 1/0").fails("22012"),
        answer_of("b").completes("UPDATE 1"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT id, v FROM t ORDER BY id").returns(&["1|10", "2|21"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2510.
#[test]
fn should_keep_the_claims_of_an_older_savepoint_after_a_newer_one_was_released() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE t SET v = 11 WHERE id = 1").completes("UPDATE 1"),
        sql("SAVEPOINT a").completes("SAVEPOINT"),
        sql("UPDATE t SET v = 21 WHERE id = 2").completes("UPDATE 1"),
        sql("SAVEPOINT b").completes("SAVEPOINT"),
        sql("UPDATE t SET v = 31 WHERE id = 3").completes("UPDATE 1"),
        sql("RELEASE b").completes("RELEASE"),
        sql("SELECT 1/0").fails("22012"),
        on("b", "UPDATE t SET v = v + 1 WHERE id > 1").completes("UPDATE 2"),
        on("b", "UPDATE t SET v = v + 1 WHERE id = 1").waits(),
        sql("ROLLBACK TO a").completes("ROLLBACK"),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").completes("UPDATE 1"),
        sql("SELECT id, v FROM t ORDER BY id").returns(&["1|12", "2|21", "3|31"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
