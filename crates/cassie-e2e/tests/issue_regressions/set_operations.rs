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

/// Refs #2428.
#[test]
fn should_give_a_literal_each_temporal_numeric_or_uuid_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (ts TIMESTAMP, tz TIMESTAMPTZ, n NUMERIC, id UUID, i \
             INTERVAL, d DATE)",
        "INSERT INTO u VALUES ('2026-01-02 03:00', '2026-01-02 03:00+00', 2.5, \
             '00000000-0000-0000-0000-00000000000a', '1 day', '2026-01-02')",
    ]);
    let script = [
        sql("SELECT ts FROM u UNION SELECT '2026-1-2 3:0'").returns(&["2026-01-02 03:00:00"]),
        sql("SELECT tz FROM u UNION SELECT '2026-01-02 04:00+01'")
            .returns(&["2026-01-02 03:00:00+00"]),
        sql("SELECT n FROM u UNION SELECT '2.50'").returns(&["2.5"]),
        sql("SELECT id FROM u UNION SELECT '00000000-0000-0000-0000-00000000000A'")
            .returns(&["00000000-0000-0000-0000-00000000000a"]),
        sql("SELECT i FROM u UNION SELECT '24:00:00'").returns(&["1 day"]),
        sql("SELECT n FROM u UNION SELECT 'x'").fails("22P02"),
        sql("SELECT id FROM u UNION SELECT 'x'").fails("22P02"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2428.
#[test]
fn should_give_a_literal_its_type_in_intersect_except_as_well_as_longer_chains() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (ts TIMESTAMP, tz TIMESTAMPTZ, n NUMERIC, id UUID, i \
             INTERVAL, d DATE)",
        "INSERT INTO u VALUES ('2026-01-02 03:00', '2026-01-02 03:00+00', 2.5, \
             '00000000-0000-0000-0000-00000000000a', '1 day', '2026-01-02')",
    ]);
    let script = [
        sql("SELECT d FROM u INTERSECT SELECT '2026-1-2'").returns(&["2026-01-02"]),
        sql("SELECT d FROM u EXCEPT SELECT '2026-1-2'").returns_nothing(),
        sql("SELECT d FROM u UNION SELECT '2026-1-2' UNION SELECT '2026-01-02'")
            .returns(&["2026-01-02"]),
        sql("SELECT d FROM u UNION SELECT '2026-1-2' UNION SELECT '2026-1-3' ORDER BY 1")
            .returns(&["2026-01-02", "2026-01-03"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
