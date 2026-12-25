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
        sql("SELECT k, vector_score(v, '[1,0]') IS NULL FROM d ORDER BY k")
            .returns(&["1|f", "2|t", "3|f"]),
        sql("SELECT vector_distance('[1,0]', NULL), vector_score('[1,0]', NULL)")
            .returns(&["NULL|NULL"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d WHERE g = 7 ORDER BY s LIMIT 5")
            .returns(&["1|0", "2|NULL"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d WHERE g = 7 ORDER BY s DESC LIMIT 1")
            .returns(&["2|NULL"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d WHERE g = 7 ORDER BY s NULLS FIRST LIMIT 1")
            .returns(&["2|NULL"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d WHERE g = 7 ORDER BY s LIMIT 1 OFFSET 1")
            .returns(&["2|NULL"]),
        sql("SELECT k, g, v <-> '[1,0]' AS s FROM d ORDER BY s DESC LIMIT 1")
            .returns(&["2|7|NULL"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d ORDER BY s LIMIT 5").returns(&[
            "1|0",
            "3|1.4142135623730951",
            "2|NULL",
        ]),
        sql("CREATE INDEX d_v ON d USING hnsw (v vector_l2_ops)").completes("CREATE INDEX"),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d ORDER BY s LIMIT 1 OFFSET 2").returns(&["2|NULL"]),
        sql("DROP INDEX d_v").completes("DROP INDEX"),
        sql("CREATE INDEX d_v ON d USING ivfflat (v vector_l2_ops) WITH (lists = 1)")
            .completes("CREATE INDEX"),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d ORDER BY s LIMIT 1 OFFSET 2").returns(&["2|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
