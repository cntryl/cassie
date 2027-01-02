//! Open issues about roles: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database, Step};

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

/// Refs #2327.
#[test]
fn should_keep_the_foreign_key_of_references_before_a_quote() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        r#"CREATE TABLE c (pid INT REFERENCES"public"."p"("id"))"#,
    ]);
    let script = [sql("INSERT INTO c VALUES (9)").fails("23503")];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2391.
#[test]
fn should_refuse_to_drop_a_role_with_schema_or_database_rights() {
    // Arrange
    let mut database = Database::with(&["CREATE ROLE rr"]);
    let script = [
        sql("GRANT USAGE ON SCHEMA public TO rr").completes("GRANT"),
        sql("DROP ROLE rr").fails("2BP01"),
        sql("REVOKE USAGE ON SCHEMA public FROM rr").completes("REVOKE"),
        sql("GRANT CONNECT ON DATABASE postgres TO rr").completes("GRANT"),
        sql("DROP ROLE rr").fails("2BP01"),
        sql("REVOKE CONNECT ON DATABASE postgres FROM rr").completes("REVOKE"),
        sql("DROP ROLE rr").completes("DROP ROLE"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2391. A new role has the right to its database without a `GRANT`.
#[test]
fn should_refuse_to_drop_a_role_only_for_a_granted_database_that_exists() {
    // Arrange
    let mut database = Database::with(&["CREATE ROLE unused", "CREATE ROLE rr"]);
    let script = [
        sql("DROP ROLE unused").completes("DROP ROLE"),
        sql("CREATE DATABASE \"MyDb\"").completes("CREATE DATABASE"),
        sql("GRANT CONNECT ON DATABASE \"MyDb\" TO rr").completes("GRANT"),
        sql("DROP ROLE rr").fails("2BP01"),
        sql("DROP DATABASE \"MyDb\"").completes("DROP DATABASE"),
        sql("DROP ROLE rr").completes("DROP ROLE"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2551.
#[test]
fn should_accept_resetting_the_session_authorization() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SET SESSION AUTHORIZATION DEFAULT").completes("SET"),
        sql("RESET SESSION AUTHORIZATION").completes("RESET"),
        sql("SELECT session_user, current_user").returns(&["root|root"]),
        sql("SET SESSION AUTHORIZATION 'someone'").fails("22023"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// A server where `view_reader` may log in and use the schema, with a table
/// that it has no right to and two views over it.
fn viewed_orders() -> Database {
    let mut database = Database::with(&[
        "CREATE TABLE orders (id INT, secret TEXT)",
        "INSERT INTO orders VALUES (1, 's'), (2, 't')",
        "CREATE VIEW open_orders AS SELECT id FROM orders",
        "CREATE MATERIALIZED VIEW order_ids AS SELECT id FROM orders",
    ]);
    database.add_login("view_reader");
    let grants = [
        sql("GRANT CONNECT ON DATABASE postgres TO view_reader").completes("GRANT"),
        sql("GRANT USAGE ON SCHEMA public TO view_reader").completes("GRANT"),
    ];
    let differences = database.differences(&grants);
    assert!(differences.is_empty(), "{differences}");
    database
}

fn view_reader(text: &str) -> Step {
    on("reader", text).logged_in_as("view_reader")
}

/// Refs #2058.
#[test]
fn should_let_a_role_read_a_view_that_it_was_granted() {
    // Arrange
    let mut database = viewed_orders();
    let script = [
        view_reader("SELECT id FROM open_orders").fails("42501"),
        view_reader("SELECT id FROM order_ids").fails("42501"),
        sql("GRANT SELECT ON TABLE public.open_orders TO view_reader").completes("GRANT"),
        sql("GRANT SELECT ON order_ids TO view_reader").completes("GRANT"),
        view_reader("SELECT id FROM open_orders ORDER BY id").returns(&["1", "2"]),
        view_reader("SELECT id FROM order_ids ORDER BY id").returns(&["1", "2"]),
        view_reader("SELECT id FROM orders").fails("42501"),
        view_reader(
            "SELECT table_name FROM information_schema.tables \
             WHERE table_name IN ('orders', 'open_orders') ORDER BY table_name",
        )
        .returns(&["open_orders"]),
        sql(
            "SELECT has_table_privilege('view_reader', 'open_orders', 'SELECT'), \
             has_table_privilege('view_reader', 'orders', 'SELECT')",
        )
        .returns(&["t|f"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2058.
#[test]
fn should_take_the_right_on_a_view_away_on_revoke_as_well_as_drop() {
    // Arrange
    let mut database = viewed_orders();
    let script = [
        sql("GRANT SELECT ON open_orders TO view_reader").completes("GRANT"),
        sql("GRANT SELECT ON order_ids TO view_reader").completes("GRANT"),
        sql("REVOKE SELECT ON open_orders FROM view_reader").completes("REVOKE"),
        sql("REVOKE SELECT ON order_ids FROM view_reader").completes("REVOKE"),
        view_reader("SELECT id FROM open_orders").fails("42501"),
        view_reader("SELECT id FROM order_ids").fails("42501"),
        sql("GRANT SELECT ON open_orders TO view_reader").completes("GRANT"),
        sql("GRANT SELECT ON order_ids TO view_reader").completes("GRANT"),
        sql("DROP VIEW open_orders").completes("DROP VIEW"),
        sql("DROP MATERIALIZED VIEW order_ids").completes("DROP MATERIALIZED VIEW"),
        sql("CREATE VIEW open_orders AS SELECT id FROM orders").completes("CREATE VIEW"),
        sql("CREATE MATERIALIZED VIEW order_ids AS SELECT id FROM orders").succeeds(),
        view_reader("SELECT id FROM open_orders").fails("42501"),
        view_reader("SELECT id FROM order_ids").fails("42501"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2845.
#[test]
fn should_refuse_an_open_session_of_a_replaced_role() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE secret (id INT)",
        "INSERT INTO secret VALUES (1)",
    ]);
    database.add_login("alice");
    let first = [
        on("old", "SELECT 1").logged_in_as("alice").returns(&["1"]),
        sql("DROP ROLE alice").completes("DROP ROLE"),
        on("old", "SELECT id FROM secret").fails("42501"),
    ];
    let before = database.differences(&first);
    database.add_login("alice");
    let script = [
        sql("GRANT USAGE ON SCHEMA public TO alice").completes("GRANT"),
        sql("GRANT SELECT ON secret TO alice").completes("GRANT"),
        on("old", "SELECT id FROM secret").fails("42501"),
        on("new", "SELECT id FROM secret")
            .logged_in_as("alice")
            .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(before.is_empty(), "{before}");
    assert!(differences.is_empty(), "{differences}");
}
