//! Open issues about alter table: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2329.
#[test]
fn should_refuse_to_add_a_column_that_the_same_statement_drops() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE w (a INT)"]);
    let statement = sql("ALTER TABLE w ADD COLUMN c INT, DROP COLUMN c").fails("42703");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2332.
#[test]
fn should_number_the_rows_of_a_table_when_a_serial_column_is_added() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "INSERT INTO t VALUES (1), (2)",
    ]);
    let script = [
        sql("ALTER TABLE t ADD COLUMN n SERIAL").completes("ALTER TABLE"),
        sql("SELECT n FROM t ORDER BY n").returns(&["1", "2"]),
        sql("INSERT INTO t (id) VALUES (3) RETURNING n").returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2511.
#[test]
fn should_choose_a_free_name_for_the_sequence_of_a_new_serial_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (x SERIAL, a INT)",
        "ALTER TABLE u RENAME COLUMN x TO n",
    ]);
    let script = [
        sql("ALTER TABLE u ADD COLUMN x SERIAL").completes("ALTER TABLE"),
        sql("INSERT INTO u (a) VALUES (5) RETURNING n, x").returns(&["1|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2511.
#[test]
fn should_refuse_to_drop_not_null_of_a_primary_key() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE k (b INT PRIMARY KEY)"]);
    let script = [
        sql("ALTER TABLE k ALTER COLUMN b DROP NOT NULL").fails("42P16"),
        sql("ALTER TABLE k DROP CONSTRAINT nothere").fails("42704"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2332.
#[test]
fn should_publish_serial_backfill_atomically_per_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE serial_atomic (id INT PRIMARY KEY, value INT)",
        "INSERT INTO serial_atomic VALUES (10, 1), (20, 2)",
    ]);
    let script = [
        sql("ALTER TABLE serial_atomic ADD COLUMN serial_value SERIAL NOT NULL")
            .completes("ALTER TABLE"),
        sql("SELECT id, serial_value FROM serial_atomic ORDER BY id").returns(&["10|1", "20|2"]),
        sql("INSERT INTO serial_atomic (id, value) VALUES (30, 3) RETURNING serial_value")
            .returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2332.
#[test]
fn should_leave_no_serial_object_when_atomic_backfill_validation_fails() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE serial_failure (id INT PRIMARY KEY)",
        "INSERT INTO serial_failure VALUES (1), (2)",
    ]);
    let script = [
        sql("ALTER TABLE serial_failure ADD COLUMN n SERIAL CHECK (n = 0)").fails("23514"),
        sql("SELECT column_name FROM information_schema.columns \
             WHERE table_name = 'serial_failure' ORDER BY 1")
        .returns(&["id"]),
        sql("SELECT relname FROM pg_class WHERE relkind = 'S' \
             AND relname = 'serial_failure_n_seq'")
        .returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2457.
#[test]
fn should_refuse_a_type_change_of_a_column_that_the_same_statement_adds() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE literal_preview (id INT PRIMARY KEY)",
        "INSERT INTO literal_preview VALUES (1)",
    ]);
    let script = [
        sql(
            "ALTER TABLE literal_preview ADD COLUMN n INT DEFAULT 0 NOT NULL, \
             ALTER COLUMN n TYPE TEXT USING n::text",
        )
        .fails("42703"),
        sql("SELECT * FROM literal_preview").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2329.
#[test]
fn should_leave_the_table_unchanged_when_an_added_column_is_also_dropped() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE w (a INT)", "INSERT INTO w VALUES (1)"]);
    let script = [
        sql("ALTER TABLE w ADD COLUMN c INT, DROP COLUMN c").fails("42703"),
        sql("SELECT column_name FROM information_schema.columns WHERE table_name = 'w'")
            .returns(&["a"]),
        sql("SELECT * FROM w").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2329.
#[test]
fn should_replace_a_column_that_one_statement_drops_as_well_as_adds() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE w (a INT, c INT)",
        "INSERT INTO w VALUES (1, 2)",
    ]);
    let script = [
        sql("ALTER TABLE w ADD COLUMN c TEXT, DROP COLUMN c").completes("ALTER TABLE"),
        sql("SELECT a, c, pg_typeof(c) FROM w").returns(&["1|NULL|text"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
