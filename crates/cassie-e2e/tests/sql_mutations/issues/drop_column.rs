//! Open issues about drop column: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2319.
#[test]
fn should_remove_the_rules_of_a_dropped_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (a INT, b INT NOT NULL)",
        "CREATE TABLE e2 (a INT, b INT UNIQUE DEFAULT 5 CHECK (b < 9))",
        "ALTER TABLE e DROP COLUMN b",
        "ALTER TABLE e2 DROP COLUMN b",
    ]);
    let script = [
        sql("INSERT INTO e VALUES (2)").completes("INSERT 0 1"),
        sql("INSERT INTO e2 (a) VALUES (2)").completes("INSERT 0 1"),
        sql("ALTER TABLE e2 ADD COLUMN b INT").completes("ALTER TABLE"),
        sql("INSERT INTO e2 (a) VALUES (4)").completes("INSERT 0 1"),
        sql("INSERT INTO e2 (a, b) VALUES (5, 20)").completes("INSERT 0 1"),
        sql("SELECT a, b FROM e2 ORDER BY a").returns(&["2|NULL", "4|NULL", "5|20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2328.
#[test]
fn should_drop_a_covered_column_after_its_index_in_one_transaction() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE v (a INT, b INT)",
        "CREATE INDEX v_i ON v (a) INCLUDE (b)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("DROP INDEX v_i").completes("DROP INDEX"),
        sql("ALTER TABLE v DROP COLUMN b").completes("ALTER TABLE"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT column_name FROM information_schema.columns WHERE table_name = 'v'")
            .returns(&["a"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2328.
#[test]
fn should_drop_a_unique_constraint_with_its_covered_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (id INT, x INT, y INT, UNIQUE (x) INCLUDE (y))",
        "INSERT INTO u VALUES (1, 1, 1)",
        "ALTER TABLE u DROP COLUMN y",
    ]);
    let statement = sql("INSERT INTO u VALUES (2, 1)").completes("INSERT 0 1");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
