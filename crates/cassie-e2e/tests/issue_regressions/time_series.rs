//! Open issues about time series: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2389.
#[test]
fn should_find_a_partition_by_the_value_of_a_numeric_constant() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e1 (tenant NUMERIC, ts TIMESTAMP, v INT)",
        "INSERT INTO e1 VALUES (1.0, '2026-01-01', 1), (1.0, '2026-01-02', 2), (1.0, \
         '2026-01-03', 3)",
        "CREATE INDEX e1_ts ON e1 USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = tenant)",
    ]);
    let script = [
        sql(
            "SELECT count(*) FROM e1 WHERE tenant = 1 AND ts >= '2026-01-01' AND ts < \
             '2026-02-01'",
        )
        .returns(&["3"]),
        sql(
            "SELECT count(*) FROM e1 WHERE tenant = 1.0 AND ts >= '2026-01-01' AND ts < \
             '2026-02-01'",
        )
        .returns(&["3"]),
        sql(
            "SELECT count(*) FROM e1 WHERE tenant = 1.00 AND ts >= '2026-01-01' AND ts < \
             '2026-02-01'",
        )
        .returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
