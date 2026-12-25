//! Open issues about projections: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2599.
#[test]
fn should_answer_from_the_table_after_a_truncate() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, tenant TEXT NOT NULL, event_at TIMESTAMP NOT \
         NULL, amount INT)",
        "INSERT INTO ev VALUES (1,'a','2026-01-01 05:00',10), (2,'b','2026-01-02 06:00',20)",
        "CREATE MATERIALIZED PROJECTION ev_p WITH (analytical = true) AS SELECT id, tenant, \
         event_at, amount FROM ev",
        "CREATE TABLE cp2 (id INT PRIMARY KEY, amount INT)",
        "TRUNCATE ev",
    ]);
    let script = [
        sql("SELECT id, amount FROM ev ORDER BY id").returns_nothing(),
        sql("SELECT id FROM ev WHERE amount = 10").returns_nothing(),
        sql("SELECT sum(amount) FROM ev").returns(&["NULL"]),
        sql("SELECT count(*) FROM ev").returns(&["0"]),
        sql("SELECT tenant, sum(amount) FROM ev GROUP BY tenant").returns_nothing(),
        sql("INSERT INTO cp2 SELECT id, amount FROM ev").completes("INSERT 0 0"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2600.
#[test]
fn should_verify_a_projection_of_fractional_timestamps_with_bounded_arrays() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a TIMESTAMP, i INT[])",
        "INSERT INTO t VALUES (1, '2026-01-01 05:00:00.125', '[0:1]={1,NULL}')",
        "CREATE MATERIALIZED PROJECTION p AS SELECT id, a, i FROM t",
    ]);
    let script = [
        sql("SELECT a::text, i::text FROM p")
            .returns(&["2026-01-01 05:00:00.125|[0:1]={1,NULL}"]),
        sql("VERIFY PROJECTION p MODE full")
            .returns(&[
                "verified|postgres.public.__cassie_projection_p_v1|full|0|0|0|f|metadata,hashes,indexes|index_entries|",
            ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2600.
#[test]
fn should_verify_a_projection_with_timestamp_columns() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a TIMESTAMP)",
        "INSERT INTO t VALUES (1, '2026-01-01 05:00:00')",
        "CREATE MATERIALIZED PROJECTION p AS SELECT id, a FROM t",
    ]);
    let script = [
        sql("VERIFY PROJECTION p MODE full")
            .returns(&[
                "verified|postgres.public.__cassie_projection_p_v1|full|0|0|0|f|metadata,hashes,indexes|index_entries|",
            ]),
        sql("REFRESH MATERIALIZED PROJECTION p")
            .completes("REFRESH MATERIALIZED PROJECTION"),
        sql("VERIFY PROJECTION p MODE full")
            .returns(&[
                "verified|postgres.public.__cassie_projection_p_v1|full|0|0|0|f|metadata,hashes,indexes|index_entries|",
            ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2600.
#[test]
fn should_verify_a_projection_with_array_columns() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, i INT[], s TEXT[], n NUMERIC(8,2)[])",
        "INSERT INTO t VALUES (1, '{1,2}', '{a,b}', '{1.50}'), (2, NULL, NULL, NULL)",
        "CREATE MATERIALIZED PROJECTION p AS SELECT id, i FROM t",
        "CREATE MATERIALIZED PROJECTION p2 AS SELECT id, s FROM t",
        "CREATE MATERIALIZED PROJECTION p3 AS SELECT id, n FROM t",
    ]);
    let script = [
        sql("VERIFY PROJECTION p MODE full")
            .returns(&[
                "verified|postgres.public.__cassie_projection_p_v1|full|0|0|0|f|metadata,hashes,indexes|index_entries|",
            ]),
        sql("VERIFY PROJECTION p2 MODE full")
            .returns(&[
                "verified|postgres.public.__cassie_projection_p2_v1|full|0|0|0|f|metadata,hashes,indexes|index_entries|",
            ]),
        sql("VERIFY PROJECTION p3 MODE full")
            .returns(&[
                "verified|postgres.public.__cassie_projection_p3_v1|full|0|0|0|f|metadata,hashes,indexes|index_entries|",
            ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
