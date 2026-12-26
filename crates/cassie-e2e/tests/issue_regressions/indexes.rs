//! Open issues about indexes: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2101.
#[test]
fn should_refuse_a_type_change_that_moves_the_condition_of_an_index() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE z (id INT PRIMARY KEY, k INT, z TIMESTAMPTZ)"]);
    let script = [
        sql("SET TIME ZONE 'Europe/Berlin'").completes("SET"),
        sql("CREATE UNIQUE INDEX z_i ON z (k) WHERE z >= '2024-01-01'").completes("CREATE INDEX"),
        sql("ALTER TABLE z ALTER COLUMN z TYPE TIMESTAMP").fails("42P17"),
        sql("ALTER TABLE z ALTER COLUMN z TYPE DATE").fails("42P17"),
        sql("INSERT INTO z VALUES (1, 1, '2023-12-31 23:30')").completes("INSERT 0 1"),
        sql("INSERT INTO z VALUES (2, 1, '2023-12-31 23:40')").completes("INSERT 0 1"),
        sql("INSERT INTO z VALUES (3, 1, '2024-01-01 00:10')").completes("INSERT 0 1"),
        sql("INSERT INTO z VALUES (4, 1, '2024-01-01 00:20')").fails("23505"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2105.
#[test]
fn should_name_the_expression_in_a_duplicate_key_error() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, email TEXT)",
        "CREATE UNIQUE INDEX t_u ON t (lower(email))",
        "INSERT INTO t VALUES (1, 'A@x')",
    ]);
    let script = [
        sql("INSERT INTO t VALUES (2, 'a@x')")
            .fails("23505")
            .with_error_field('D', "Key (lower(email))=(a@x) already exists.")
            .with_error_field('n', "t_u")
            .with_error_field('c', "none"),
        sql("INSERT INTO t VALUES (2, 'A@X')")
            .fails("23505")
            .with_error_field('D', "Key (lower(email))=(a@x) already exists."),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2105.
#[test]
fn should_name_every_expression_in_a_duplicate_key_error() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE multi (email TEXT, display_name TEXT)",
        "CREATE UNIQUE INDEX multi_u ON multi (lower(email), lower(display_name))",
        "INSERT INTO multi VALUES ('A@x', 'Ada')",
    ]);
    let statement = sql("INSERT INTO multi VALUES ('a@X', 'ADA')")
        .fails("23505")
        .with_error_field(
            'M',
            r#"duplicate key value violates unique constraint "multi_u""#,
        )
        .with_error_field(
            'D',
            "Key (lower(email), lower(display_name))=(a@x, ada) already exists.",
        )
        .with_error_field('n', "multi_u")
        .with_error_field('c', "none");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2105.
#[test]
fn should_name_a_column_and_expression_in_a_duplicate_key_error() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE mixed (account_id INT, email TEXT)",
        "CREATE UNIQUE INDEX mixed_u ON mixed (account_id, lower(email))",
        "INSERT INTO mixed VALUES (7, 'A@x')",
    ]);
    let statement = sql("INSERT INTO mixed VALUES (7, 'a@X')")
        .fails("23505")
        .with_error_field(
            'M',
            r#"duplicate key value violates unique constraint "mixed_u""#,
        )
        .with_error_field(
            'D',
            "Key (account_id, lower(email))=(7, a@x) already exists.",
        )
        .with_error_field('n', "mixed_u")
        .with_error_field('c', "none");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2171.
#[test]
fn should_name_the_key_in_a_unique_violation_of_an_expression_index() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (e TEXT)",
        "CREATE UNIQUE INDEX ue ON u (lower(e))",
        "INSERT INTO u VALUES ('A')",
    ]);
    let statement = sql("INSERT INTO u VALUES ('a')")
        .fails("23505")
        .with_error_field(
            'M',
            r#"duplicate key value violates unique constraint "ue""#,
        )
        .with_error_field('D', "Key (lower(e))=(a) already exists.")
        .with_error_field('n', "ue");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2438.
#[test]
fn should_allow_unique_using_index_to_keep_its_backing_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE attached (id INT, v INT)",
        "CREATE UNIQUE INDEX attached_v_key ON attached (v)",
    ]);
    let script = [
        sql("ALTER TABLE attached ADD CONSTRAINT attached_v_key \
             UNIQUE USING INDEX attached_v_key")
        .completes("ALTER TABLE"),
        sql(
            "SELECT conname, conindid::BIGINT = 'attached_v_key'::regclass::BIGINT \
             FROM pg_constraint WHERE conrelid = 'attached'::regclass \
             AND contype = 'u'",
        )
        .returns(&["attached_v_key|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2358.
#[test]
fn should_reject_unique_using_index_name_that_belongs_to_another_object() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE owner (id INT)",
        "CREATE UNIQUE INDEX backing_index ON owner (id)",
        "CREATE TABLE wanted_name (id INT)",
    ]);
    let statement =
        sql("ALTER TABLE owner ADD CONSTRAINT wanted_name UNIQUE USING INDEX backing_index")
            .fails("42P07");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
