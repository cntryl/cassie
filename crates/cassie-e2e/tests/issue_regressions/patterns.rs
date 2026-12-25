//! Open issues about patterns: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2521.
#[test]
fn should_accept_like_with_escape_on_a_catalog_name_column() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT nspname FROM pg_namespace WHERE nspname LIKE 'pub%' ESCAPE '/'")
            .returns(&["public"]),
        sql("SELECT nspname FROM pg_namespace WHERE nspname ILIKE 'PUB%' ESCAPE '/'")
            .returns(&["public"]),
        sql(
            "SELECT nspname FROM pg_namespace WHERE nspname NOT LIKE $1::varchar || '%' ESCAPE \
             '/' ORDER BY nspname",
        )
        .bind(&["pg/_"])
        // Cassie keeps its graph types in the schema `cassie_graph`.
        .returns(&["cassie_graph", "information_schema", "public"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2588.
#[test]
fn should_accept_qualified_pattern_operators() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, s TEXT)",
        "INSERT INTO t VALUES (1, 'public'), (2, 'pg_x')",
    ]);
    let script = [
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.~) '^pg_'").returns(&["2"]),
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.!~) '^pg_'").returns(&["1"]),
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.~~) 'pub%'").returns(&["1"]),
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.!~~) 'pub%'").returns(&["2"]),
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.~~*) 'PUB%'").returns(&["1"]),
        sql(
            "SELECT nspname FROM pg_catalog.pg_namespace WHERE nspname OPERATOR(pg_catalog.~~) \
             'pub%'",
        )
        .returns(&["public"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
