//! `CREATE OR REPLACE VIEW` and view changes inside a transaction (#2573). Expected
//! results are those of `PostgreSQL`.

use crate::support_sql_script::{sql, Database};

/// Refs #2573.
#[test]
fn should_replace_a_view_as_well_as_add_columns_at_its_end() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10)",
        "CREATE VIEW v AS SELECT id FROM t",
    ]);
    let script = [
        sql("CREATE OR REPLACE VIEW v AS SELECT id, n FROM t").completes("CREATE VIEW"),
        sql("SELECT * FROM v").returns(&["1|10"]),
        sql("CREATE OR REPLACE VIEW v AS SELECT id FROM t").fails("42P16"),
        sql("CREATE OR REPLACE VIEW v AS SELECT id, n::text AS n FROM t").fails("42P16"),
        sql("CREATE OR REPLACE VIEW v AS SELECT id AS k, n FROM t").fails("42P16"),
        sql("SELECT * FROM v").returns(&["1|10"]),
        sql("CREATE OR REPLACE VIEW fresh AS SELECT 1 AS x").completes("CREATE VIEW"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2573.
#[test]
fn should_create_replace_as_well_as_drop_views_inside_a_transaction() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10)",
        "CREATE VIEW v AS SELECT id FROM t",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("CREATE VIEW v2 AS SELECT id FROM t").completes("CREATE VIEW"),
        sql("SELECT * FROM v2").returns(&["1"]),
        sql("COMMIT").completes("COMMIT"),
        sql("BEGIN").completes("BEGIN"),
        sql("DROP VIEW v").completes("DROP VIEW"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT * FROM v").returns(&["1"]),
        sql("BEGIN").completes("BEGIN"),
        sql("CREATE OR REPLACE VIEW v2 AS SELECT id, n FROM t").completes("CREATE VIEW"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT * FROM v2").returns(&["1"]),
        sql("BEGIN").completes("BEGIN"),
        sql("CREATE VIEW v3 AS SELECT 1 AS x").completes("CREATE VIEW"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT * FROM v3").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2573.
#[test]
fn should_create_a_recursive_view() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "CREATE RECURSIVE VIEW rv (n) AS VALUES (1) UNION ALL SELECT n + 1 FROM rv WHERE n < 3",
        )
        .completes("CREATE VIEW"),
        sql("SELECT n FROM rv ORDER BY n").returns(&["1", "2", "3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
