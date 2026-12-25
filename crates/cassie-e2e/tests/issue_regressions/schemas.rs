//! Open issues about schemas: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2399.
#[test]
fn should_accept_if_exists_for_a_missing_schema() {
    // Arrange
    let mut database = Database::with(&[]);
    let statement = sql("DROP SCHEMA IF EXISTS nosuch")
        .notifies(r#"NOTICE 00000: schema "nosuch" does not exist, skipping"#)
        .completes("DROP SCHEMA");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2399.
#[test]
fn should_drop_a_schema_that_holds_a_materialized_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA sm",
        "CREATE TABLE sm.a (x INT)",
        "CREATE MATERIALIZED VIEW sm.m AS SELECT x FROM sm.a",
    ]);
    let script = [
        sql("DROP SCHEMA sm CASCADE").completes("DROP SCHEMA"),
        sql("SELECT * FROM sm.m").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
