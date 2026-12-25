//! Open issues about roles: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2327.
#[test]
fn should_keep_spaces_around_a_quoted_role_name() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE ROLE " spaced ""#]);
    let script = [
        sql("CREATE ROLE spaced").completes("CREATE ROLE"),
        sql("SELECT rolname FROM pg_roles WHERE rolname LIKE '%spaced%' ORDER BY rolname")
            .returns(&[" spaced ", "spaced"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2327.
#[test]
fn should_accept_references_before_a_quote() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE p (id INT PRIMARY KEY)"]);
    let statement =
        sql(r#"CREATE TABLE c (pid INT REFERENCES"public"."p"("id"))"#).completes("CREATE TABLE");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2391.
#[test]
fn should_refuse_to_drop_a_role_that_still_has_rights() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE z (x INT)",
        "CREATE ROLE rr",
        "GRANT SELECT ON z TO rr",
    ]);
    let script = [
        sql("DROP ROLE rr").fails("2BP01"),
        sql("REVOKE SELECT ON z FROM rr").completes("REVOKE"),
        sql("DROP ROLE rr").completes("DROP ROLE"),
        sql("CREATE ROLE rr").completes("CREATE ROLE"),
        sql("SELECT has_table_privilege('rr', 'z', 'SELECT')").returns(&["f"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
