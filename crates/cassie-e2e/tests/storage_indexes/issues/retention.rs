//! Open issues about retention: each test shows the right answers.

use crate::support_sql_script::{answer_of, on, sql, Database};

/// Refs #2103.
#[test]
fn should_wait_for_a_row_that_a_transaction_holds_when_retention_deletes_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, at TIMESTAMP, v INT)",
        "INSERT INTO e VALUES (1, '2020-01-01', 1), (2, '2026-01-01', 1)",
        "CREATE RETENTION POLICY p ON e USING at RETAIN FOR '30 days'",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE e SET v = 2 WHERE id = 1").completes("UPDATE 1"),
        on("b", "ENFORCE RETENTION POLICY p AT '2026-01-02T00:00:00Z'").waits(),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").completes("ENFORCE RETENTION 1"),
        sql("SELECT id, v FROM e ORDER BY id").returns(&["2|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2505.
#[test]
fn should_accept_a_timestamptz_column_in_a_retention_policy() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE tz (id INT PRIMARY KEY, at TIMESTAMPTZ)",
        "INSERT INTO tz VALUES (1, '2020-01-01 00:00+00'), (2, '2026-01-01 00:00+00')",
        // Half an hour before the cutoff instant, written with a later wall clock time.
        "INSERT INTO tz VALUES (3, '2025-12-03 00:30+01')",
    ]);
    let script = [
        sql("CREATE RETENTION POLICY p ON tz USING at RETAIN FOR '30 days'").succeeds(),
        sql("ENFORCE RETENTION POLICY p AT '2026-01-02T00:00:00Z'")
            .completes("ENFORCE RETENTION 2"),
        sql("SELECT id FROM tz").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2505.
#[test]
fn should_expire_a_row_at_minus_infinity() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ti (id INT PRIMARY KEY, at TIMESTAMP)",
        "INSERT INTO ti VALUES (1, '-infinity'), (2, '2026-01-01')",
        "CREATE RETENTION POLICY p ON ti USING at RETAIN FOR '30 days'",
    ]);
    let script = [
        sql("ENFORCE RETENTION POLICY p AT '2026-01-02T00:00:00Z'")
            .completes("ENFORCE RETENTION 1"),
        sql("SELECT id FROM ti").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2506.
#[test]
fn should_keep_a_retention_policy_on_its_renamed_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, expires_at TIMESTAMP, created_at TIMESTAMP)",
        "INSERT INTO e VALUES (1, '2999-01-01', '2000-01-01'), (2, '2000-01-01', '2999-01-01')",
        "CREATE RETENTION POLICY kp ON e USING expires_at RETAIN FOR '1 day'",
        "ALTER TABLE e RENAME COLUMN expires_at TO keep_until",
        "ALTER TABLE e RENAME COLUMN created_at TO expires_at",
    ]);
    let script = [
        sql("SELECT timestamp_field FROM pg_catalog.pg_retention_policies")
            .returns(&["keep_until"]),
        sql("ENFORCE RETENTION POLICY kp AT '2026-01-01T00:00:00Z'")
            .completes("ENFORCE RETENTION 1"),
        sql("SELECT id FROM e").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
