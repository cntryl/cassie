//! Open issues about create table as: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2230.
#[test]
fn should_accept_more_sources_in_create_table_as() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE c1 AS VALUES (2, 'b'), (1, 'a') ORDER BY 1").completes("SELECT 2"),
        sql("SELECT column1, column2 FROM c1 ORDER BY 1").returns(&["1|a", "2|b"]),
        sql("CREATE TABLE c3 AS SELECT $1::int AS n")
            .bind(&["7"])
            .completes("SELECT 1"),
        sql("SELECT n FROM c3").returns(&["7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2290.
#[test]
fn should_answer_create_table_as_with_the_tags_of_postgresql() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE a (id INT)", "INSERT INTO a VALUES (1), (2)"]);
    let script = [
        sql("CREATE TABLE b AS SELECT * FROM a WITH NO DATA").completes("CREATE TABLE AS"),
        sql("CREATE MATERIALIZED VIEW m AS SELECT * FROM a").completes("SELECT 2"),
        sql("CREATE MATERIALIZED VIEW empty_m AS SELECT * FROM a WHERE id < 0")
            .completes("SELECT 0"),
        sql("CREATE MATERIALIZED VIEW IF NOT EXISTS m AS SELECT * FROM a")
            .completes("CREATE MATERIALIZED VIEW"),
        sql("CREATE TABLE IF NOT EXISTS b AS SELECT * FROM a").completes("CREATE TABLE AS"),
        sql("SELECT count(*) FROM b").returns(&["0"]),
        sql("CREATE MATERIALIZED VIEW n AS SELECT * FROM a WITH NO DATA")
            .completes("CREATE MATERIALIZED VIEW"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2524.
#[test]
fn should_create_a_table_from_array_agg_of_a_char_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE r_s (c3 CHAR(3))",
        "INSERT INTO r_s VALUES ('ab')",
    ]);
    let script = [
        sql("CREATE TABLE r_5 AS SELECT array_agg(c3) v FROM r_s").completes("SELECT 1"),
        sql("SELECT v FROM r_5").returns(&[r#"{"ab "}"#]),
        sql("CREATE MATERIALIZED VIEW r_6 AS SELECT array_agg(c3) v FROM r_s")
            .completes("SELECT 1"),
        sql("SELECT v FROM r_6").returns(&[r#"{"ab "}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2290.
#[test]
fn should_answer_create_table_as_with_the_tags_of_postgresql_in_the_extended_protocol() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE a (id INT)", "INSERT INTO a VALUES (1), (2)"]);
    let script = [
        sql("CREATE TABLE b AS SELECT * FROM a WITH NO DATA")
            .bind(&[])
            .completes("CREATE TABLE AS"),
        sql("CREATE MATERIALIZED VIEW m AS SELECT * FROM a")
            .bind(&[])
            .completes("SELECT 2"),
        sql("CREATE MATERIALIZED VIEW n AS SELECT * FROM a WITH NO DATA")
            .bind(&[])
            .completes("CREATE MATERIALIZED VIEW"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
