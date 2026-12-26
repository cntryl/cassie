//! The detail and schema of constraint violations (#2554), as `PostgreSQL` sends
//! them.

use crate::support_sql_script::{sql, Database};

/// Refs #2554.
#[test]
fn should_name_the_key_as_well_as_schema_of_a_unique_violation() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE efp (id INT PRIMARY KEY)",
        "CREATE TABLE ef (id INT PRIMARY KEY, name TEXT UNIQUE, p INT REFERENCES efp(id), q INT CHECK (q > 0), r INT NOT NULL)",
        "INSERT INTO efp VALUES (1)",
        "INSERT INTO ef VALUES (1, 'a', 1, 1, 1)",
    ]);
    let script = [
        sql("INSERT INTO ef VALUES (1, 'b', 1, 1, 1)")
            .fails("23505")
            .with_error_field('D', "Key (id)=(1) already exists.")
            .with_error_field('s', "public"),
        sql("INSERT INTO ef VALUES (2, 'a', 1, 1, 1)")
            .fails("23505")
            .with_error_field('D', "Key (name)=(a) already exists.")
            .with_error_field('s', "public"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2554.
#[test]
fn should_name_the_key_as_well_as_schema_of_a_foreign_key_violation() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE efp (id INT PRIMARY KEY)",
        "CREATE TABLE ef (id INT PRIMARY KEY, name TEXT UNIQUE, p INT REFERENCES efp(id), q INT CHECK (q > 0), r INT NOT NULL)",
        "INSERT INTO efp VALUES (1)",
        "INSERT INTO ef VALUES (1, 'a', 1, 1, 1)",
    ]);
    let script = [
        sql("INSERT INTO ef VALUES (2, 'b', 9, 1, 1)")
            .fails("23503")
            .with_error_field('D', r#"Key (p)=(9) is not present in table "efp"."#)
            .with_error_field('s', "public"),
        sql("DELETE FROM efp WHERE id = 1")
            .fails("23503")
            .with_error_field('D', r#"Key (id)=(1) is still referenced from table "ef"."#)
            .with_error_field('s', "public"),
        sql("UPDATE efp SET id = 2 WHERE id = 1")
            .fails("23503")
            .with_error_field('D', r#"Key (id)=(1) is still referenced from table "ef"."#)
            .with_error_field('s', "public"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2554.
#[test]
fn should_name_the_schema_of_check_as_well_as_not_null_violations() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE efp (id INT PRIMARY KEY)",
        "CREATE TABLE ef (id INT PRIMARY KEY, name TEXT UNIQUE, p INT REFERENCES efp(id), q INT CHECK (q > 0), r INT NOT NULL)",
        "INSERT INTO efp VALUES (1)",
        "INSERT INTO ef VALUES (1, 'a', 1, 1, 1)",
    ]);
    let script = [
        sql("INSERT INTO ef VALUES (2, 'b', 1, 0, 1)")
            .fails("23514")
            .with_error_field('s', "public"),
        sql("INSERT INTO ef VALUES (2, 'b', 1, 1, NULL)")
            .fails("23502")
            .with_error_field('s', "public"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2554.
#[test]
fn should_name_a_schema_other_than_public_in_a_violation() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE TABLE s1.k (a INT, b INT, UNIQUE (a, b))",
        "INSERT INTO s1.k VALUES (1, 2)",
    ]);
    let script = [sql("INSERT INTO s1.k VALUES (1, 2)")
        .fails("23505")
        .with_error_field('D', "Key (a, b)=(1, 2) already exists.")
        .with_error_field('s', "s1")];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
