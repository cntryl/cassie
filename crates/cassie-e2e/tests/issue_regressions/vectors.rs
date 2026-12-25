//! Open issues about vectors: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2489.
#[test]
fn should_treat_a_missing_vector_the_same_way_on_every_read() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE TABLE d (k INT PRIMARY KEY, g INT, v VECTOR(2))",
        "INSERT INTO d VALUES (1, 7, '[1,0]'), (2, 7, NULL), (3, 8, '[0,1]')",
        "CREATE INDEX d_g ON d (g)",
    ]);
    let script = [
        sql("SELECT k, vector_distance(v, '[1,0]') IS NULL FROM d ORDER BY k")
            .returns(&["1|f", "2|t", "3|f"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d WHERE g = 7 ORDER BY s LIMIT 5")
            .returns(&["1|0", "2|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
