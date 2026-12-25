//! Defects that are known but have no issue of their own.

use crate::support_sql_script::{sql, Database};

const PARENT_AND_CHILD: [&str; 4] = [
    "CREATE TABLE parent (id INT PRIMARY KEY)",
    "CREATE TABLE child (id INT PRIMARY KEY, parent INT REFERENCES parent (id))",
    "INSERT INTO parent VALUES (1), (2)",
    "INSERT INTO child VALUES (1, 1)",
];

/// The check at `COMMIT` still finds the truncated child rows and fails with `23503`.
/// Found in the review of #2626.
#[test]
fn should_delete_a_parent_whose_children_were_truncated_in_the_transaction() {
    // Arrange
    let mut database = Database::with(&PARENT_AND_CHILD);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("TRUNCATE child").completes("TRUNCATE TABLE"),
        sql("DELETE FROM parent WHERE id = 1").completes("DELETE 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id FROM parent").returns(&["2"]),
        sql("SELECT count(*) FROM child").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The same check for a parent key that moves. Found in the review of #2626.
#[test]
fn should_move_a_parent_key_whose_children_were_truncated_in_the_transaction() {
    // Arrange
    let mut database = Database::with(&PARENT_AND_CHILD);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("TRUNCATE child").completes("TRUNCATE TABLE"),
        sql("UPDATE parent SET id = 10 WHERE id = 1").completes("UPDATE 1"),
        sql("INSERT INTO child VALUES (1, 10)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, parent FROM child").returns(&["1|10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Old rows show NULL in the new column until `COMMIT`, and an `UPDATE` stores results of that NULL.
#[test]
fn should_read_the_default_of_a_column_added_in_a_repeatable_read_transaction() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql("BEGIN ISOLATION LEVEL REPEATABLE READ").completes("BEGIN"),
        sql("SELECT id FROM t ORDER BY id").returns(&["1", "2"]),
        sql("ALTER TABLE t ADD COLUMN c INT DEFAULT 7").completes("ALTER TABLE"),
        sql("SELECT id, n, c FROM t ORDER BY id").returns(&["1|1|7", "2|2|7"]),
        sql("UPDATE t SET n = n + c").completes("UPDATE 2"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, n, c FROM t ORDER BY id").returns(&["1|8|7", "2|9|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// `COMMIT` fails with `40001` although no other session is there.
#[test]
fn should_commit_a_truncate_after_a_column_with_a_default_was_added() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("ALTER TABLE t ADD COLUMN c INT DEFAULT 7").completes("ALTER TABLE"),
        sql("TRUNCATE t").completes("TRUNCATE TABLE"),
        sql("INSERT INTO t (id, n) VALUES (3, 3)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, n, c FROM t").returns(&["3|3|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The column is described as `text`.
#[test]
fn should_describe_the_current_schema_as_a_name() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT current_database()")
            .types(&[19])
            .returns(&["postgres"]),
        sql("SELECT current_schema()")
            .types(&[19])
            .returns(&["public"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// A timestamp from an array is read as UTC, and a timestamp column in the zone of the session.
#[test]
fn should_convert_an_array_element_in_the_time_zone_of_the_session() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE source (id INT PRIMARY KEY, times TIMESTAMP[])",
        "CREATE TABLE target (id INT PRIMARY KEY, at TIMESTAMPTZ)",
        "INSERT INTO source VALUES (1, '{2026-07-04 10:00}')",
    ]);
    let script = [
        sql("SET TimeZone = 'America/New_York'").completes("SET"),
        sql("INSERT INTO target SELECT id, times[1] FROM source").completes("INSERT 0 1"),
        sql("SELECT at FROM target").returns(&["2026-07-04 10:00:00-04"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The constant is read again in the zone of each reader and of each `EXECUTE`.
#[test]
fn should_keep_a_time_constant_of_a_view_or_a_prepared_statement() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, at TIMESTAMPTZ)",
        "INSERT INTO t VALUES (1, '2026-01-05 10:00Z')",
    ]);
    let script = [
        sql("SET TimeZone = 'UTC'").completes("SET"),
        sql("CREATE VIEW v AS SELECT id FROM t WHERE at = '2026-01-05 10:00'")
            .completes("CREATE VIEW"),
        sql("PREPARE p AS INSERT INTO t VALUES (2, '2026-03-03 10:00')").completes("PREPARE"),
        sql("SELECT id FROM v").returns(&["1"]),
        sql("SET TimeZone = 'America/New_York'").completes("SET"),
        sql("SELECT id FROM v").returns(&["1"]),
        sql("EXECUTE p").completes("INSERT 0 1"),
        sql("SELECT at FROM t WHERE id = 2").returns(&["2026-03-03 05:00:00-05"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Every row but the last one of the statement sees a later value of the sequence.
#[test]
fn should_return_the_sequence_value_of_each_updated_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE s",
        "CREATE TABLE t (id INT PRIMARY KEY, n BIGINT)",
        "INSERT INTO t VALUES (1, 0), (2, 0), (3, 0)",
    ]);
    let script = [
        sql("UPDATE t SET n = nextval('s') RETURNING n = currval('s')").returns(&["t", "t", "t"]),
        sql("UPDATE t SET n = nextval('s') RETURNING n = lastval()").returns(&["t", "t", "t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
