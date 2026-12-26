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

/// Refs #2599. A pending `TRUNCATE` empties the table for its own transaction, and a
/// rolled back one leaves the projection ready.
#[test]
fn should_answer_from_the_table_while_a_truncate_is_pending() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, amount INT)",
        "INSERT INTO ev VALUES (1, 10), (2, 20)",
        "CREATE MATERIALIZED PROJECTION ev_p WITH (analytical = true) AS SELECT id, amount \
         FROM ev",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("TRUNCATE ev").completes("TRUNCATE TABLE"),
        sql("SELECT id, amount FROM ev ORDER BY id").returns_nothing(),
        sql("SELECT sum(amount) FROM ev").returns(&["NULL"]),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT id FROM ev ORDER BY id").returns(&["1", "2"]),
        sql("SELECT state FROM pg_catalog.pg_materialized_projections").returns(&["ready"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2599.
#[test]
fn should_mark_the_projections_of_truncated_tables_stale() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE parent (id INT PRIMARY KEY)",
        "CREATE TABLE child (id INT PRIMARY KEY, parent_id INT REFERENCES parent (id))",
        "INSERT INTO parent VALUES (1)",
        "INSERT INTO child VALUES (1, 1)",
        "CREATE MATERIALIZED PROJECTION child_p WITH (analytical = true) AS SELECT id, \
         parent_id FROM child",
    ]);
    let state = "SELECT state FROM pg_catalog.pg_materialized_projections";
    let script = [
        sql("TRUNCATE parent CASCADE").completes("TRUNCATE TABLE"),
        sql("SELECT id, parent_id FROM child").returns_nothing(),
        sql(state).returns(&["stale"]),
        sql("REFRESH MATERIALIZED PROJECTION child_p").completes("REFRESH MATERIALIZED PROJECTION"),
        sql(state).returns(&["ready"]),
        sql("SELECT id, parent_id FROM child").returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2600. A column of every type that the issue lists, with a value and with NULL,
/// after `CREATE`, `REFRESH` and `BUILD VERSION`.
#[test]
fn should_verify_a_projection_of_every_column_type() {
    // Arrange
    let types = [
        ("INT", "1"),
        ("BIGINT", "1"),
        ("SMALLINT", "1"),
        ("NUMERIC", "1.5"),
        ("NUMERIC(10,2)", "1.5"),
        ("FLOAT", "1.5"),
        ("REAL", "1.5"),
        ("TEXT", "'a'"),
        ("VARCHAR(5)", "'a'"),
        ("CHAR(3)", "'a'"),
        ("BOOLEAN", "true"),
        ("DATE", "'2026-01-01'"),
        ("TIMESTAMP", "'2026-01-01 05:00:00.125'"),
        ("TIMESTAMPTZ", "'2026-01-01 05:00:00+01'"),
        ("TIME", "'05:00:00'"),
        ("INTERVAL", "'1 day'"),
        ("UUID", "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'"),
        ("JSON", "'{\"a\":1}'"),
        ("JSONB", "'{\"a\":1}'"),
        ("BYTEA", "'\\x01ff'"),
        ("INET", "'10.0.0.1'"),
        ("INT[]", "'{1,2}'"),
        ("TEXT[]", "'{a,b}'"),
        ("NUMERIC(8,2)[]", "'{1.50}'"),
    ];
    let mut database = Database::with(&[]);
    let mut script = Vec::new();
    for (position, (data_type, value)) in types.iter().enumerate() {
        let name = format!("p{position}");
        let verified = |version: &str, clause: &str| {
            sql(&format!("VERIFY PROJECTION {name}{clause} MODE full")).returns(&[&format!(
                "verified|postgres.public.__cassie_projection_{name}_{version}|full|0|0|0|f|\
                 metadata,hashes,indexes|index_entries|"
            )])
        };
        script.extend([
            sql(&format!(
                "CREATE TABLE t{position} (id INT PRIMARY KEY, c {data_type})"
            ))
            .succeeds(),
            sql(&format!(
                "INSERT INTO t{position} VALUES (1, {value}), (2, NULL)"
            ))
            .completes("INSERT 0 2"),
            sql(&format!(
                "CREATE MATERIALIZED PROJECTION {name} AS SELECT id, c FROM t{position}"
            ))
            .succeeds(),
            verified("v1", ""),
            sql(&format!("REFRESH MATERIALIZED PROJECTION {name}")).succeeds(),
            verified("v1", ""),
            sql(&format!(
                "ALTER MATERIALIZED PROJECTION {name} BUILD VERSION"
            ))
            .succeeds(),
            verified("v2", " VERSION v2"),
        ]);
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
