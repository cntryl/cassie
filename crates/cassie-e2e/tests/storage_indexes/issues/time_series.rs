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

/// Refs #2389. Rows written as `1`, `1.0` and `1.00` are one partition, for literals and
/// for parameters.
#[test]
fn should_keep_every_spelling_of_a_number_in_one_partition() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e1 (tenant NUMERIC, ts TIMESTAMP, v INT)",
        "CREATE INDEX e1_ts ON e1 USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = tenant)",
        "INSERT INTO e1 VALUES (1, '2026-01-01', 1), (1.0, '2026-01-02', 2), (1.00, \
         '2026-01-03', 3)",
    ]);
    let query = "SELECT count(*) FROM e1 WHERE tenant = $1 AND ts >= '2026-01-01' AND ts < \
                 '2026-02-01'";
    let script = [
        sql(
            "SELECT count(*) FROM e1 WHERE tenant = 1 AND ts >= '2026-01-01' AND ts < \
             '2026-02-01'",
        )
        .returns(&["3"]),
        sql(query).bind(&["1"]).returns(&["3"]),
        sql(query).bind(&["1.000"]).returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2389. Other partition types whose values have more than one spelling.
#[test]
fn should_find_a_partition_by_any_spelling_of_its_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE z (k TIMESTAMPTZ, ts TIMESTAMP)",
        "CREATE TABLE u (k UUID, ts TIMESTAMP)",
        "CREATE TABLE b (k BOOLEAN, ts TIMESTAMP)",
        "CREATE INDEX z_ts ON z USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = k)",
        "CREATE INDEX u_ts ON u USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = k)",
        "CREATE INDEX b_ts ON b USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = k)",
        "INSERT INTO z VALUES ('2026-01-01T00:00:00Z', '2026-01-01')",
        "INSERT INTO u VALUES ('a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '2026-01-01')",
        "INSERT INTO b VALUES (true, '2026-01-01')",
    ]);
    let script = [
        sql(
            "SELECT count(*) FROM z WHERE k = '2026-01-01T01:00:00+01:00' AND ts >= \
             '2026-01-01' AND ts < '2026-02-01'",
        )
        .returns(&["1"]),
        sql(
            "SELECT count(*) FROM u WHERE k = '{A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11}' AND \
             ts >= '2026-01-01' AND ts < '2026-02-01'",
        )
        .returns(&["1"]),
        sql(
            "SELECT count(*) FROM b WHERE k = 'yes' AND ts >= '2026-01-01' AND ts < \
             '2026-02-01'",
        )
        .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
