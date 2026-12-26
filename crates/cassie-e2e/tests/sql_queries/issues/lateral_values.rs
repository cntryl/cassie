//! Open issues about `LATERAL (VALUES ...)`: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2622 and #2355.
#[test]
fn should_evaluate_lateral_values_for_each_outer_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (k INT PRIMARY KEY, v INT)",
        "INSERT INTO s VALUES (1, 9), (2, 10), (3, 100)",
    ]);
    let script = [
        sql(
            "SELECT s.k, x.name, x.val FROM s CROSS JOIN LATERAL (VALUES ('v', s.v), \
             ('k', s.k)) x(name, val) WHERE x.val > 5 ORDER BY 1, 2",
        )
        .returns(&["1|v|9", "2|v|10", "3|v|100"]),
        sql(
            "SELECT s.k, max(x.val) FROM s CROSS JOIN LATERAL (VALUES (s.v), (s.k)) \
             x(val) GROUP BY s.k ORDER BY 1",
        )
        .returns(&["1|9", "2|10", "3|100"]),
        sql(
            "SELECT s.k, x.val FROM s LEFT JOIN LATERAL (VALUES (s.v)) x(val) ON true \
             ORDER BY 1",
        )
        .returns(&["1|9", "2|10", "3|100"]),
        sql("SELECT s.k, x.val FROM s CROSS JOIN LATERAL (VALUES (s.v + 1)) x(val) ORDER BY 1")
            .returns(&["1|10", "2|11", "3|101"]),
        sql("SELECT s.k, x.val FROM s CROSS JOIN LATERAL (VALUES (s.v + $1)) x(val) ORDER BY 1")
            .returns(&["1|10", "2|11", "3|101"])
            .declare(&[23])
            .bind(&["1"]),
        sql("CREATE VIEW lv AS SELECT s.k, x.val FROM s, LATERAL (VALUES (s.v), (s.k)) x(val)")
            .completes("CREATE VIEW"),
        sql("SELECT * FROM lv ORDER BY 1, 2")
            .returns(&["1|1", "1|9", "2|2", "2|10", "3|3", "3|100"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
