//! Open issues about set operations: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2428.
#[test]
fn should_give_a_literal_the_type_of_the_other_side() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d1 (id INT, d DATE)",
        "INSERT INTO d1 VALUES (1, '2026-01-02'), (2, '2026-10-02')",
    ]);
    let script = [
        sql("SELECT d FROM d1 UNION SELECT '2026-1-2' ORDER BY 1")
            .returns(&["2026-01-02", "2026-10-02"]),
        sql("SELECT d FROM d1 UNION ALL SELECT 'infinity' ORDER BY 1").returns(&[
            "2026-01-02",
            "2026-10-02",
            "infinity",
        ]),
        sql("SELECT d FROM d1 UNION ALL SELECT 'nodate' ORDER BY 1").fails("22007"),
        sql("SELECT '2026-1-2' UNION SELECT d FROM d1 ORDER BY 1")
            .returns(&["2026-01-02", "2026-10-02"]),
        sql("SELECT d FROM d1 UNION SELECT NULL ORDER BY 1").returns(&[
            "2026-01-02",
            "2026-10-02",
            "NULL",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
