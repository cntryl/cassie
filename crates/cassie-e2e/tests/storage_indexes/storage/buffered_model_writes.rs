//! Observe the options Cassie actually passes to native commits during SQL writes.

use cassie::midge::adapter::{observe_native_commits, NativeCommitObservation};
use cassie::types::Value;
use cassie_test_support::support_sql_fixture::{sql_fixture, SqlFixture};

fn writes(fixture: &SqlFixture, statements: &[&str]) -> NativeCommitObservation {
    let ((), native) = observe_native_commits(|| {
        for sql in statements {
            fixture
                .execute(sql)
                .unwrap_or_else(|err| panic!("{sql}: {err}"));
        }
    });
    native
}

fn assert_buffered(native: &NativeCommitObservation) {
    assert!(
        native.attempted > 0,
        "no native commit was observed: {native:?}"
    );
    assert_eq!(native.succeeded, native.attempted, "{native:?}");
    assert_eq!(
        native.local_buffered_attempts, native.attempted,
        "{native:?}"
    );
}

#[test]
fn should_buffer_default_row_inserts_in_each_transaction_mode() {
    // Arrange
    let fixture = sql_fixture("buffered-row", &["CREATE TABLE items (id BIGINT)"]);

    // Act
    let explicit = writes(
        &fixture,
        &["BEGIN", "INSERT INTO items VALUES (1)", "COMMIT"],
    );
    let implicit = writes(&fixture, &["INSERT INTO items VALUES (2)"]);

    // Assert
    assert_buffered(&explicit);
    assert_buffered(&implicit);
    assert_eq!(
        fixture.rows("SELECT COUNT(*) FROM items"),
        [[Value::Int64(2)]]
    );
}

#[test]
fn should_buffer_property_graph_writes() {
    // Arrange
    let fixture = sql_fixture(
        "buffered-graph",
        &[
            "CREATE TABLE nodes (id BIGINT PRIMARY KEY)",
            "CREATE TABLE edges (id BIGINT PRIMARY KEY, src BIGINT NOT NULL, dst BIGINT NOT NULL)",
        ],
    );

    // Act
    let graph = writes(&fixture, &["CREATE PROPERTY GRAPH g VERTEX TABLES (nodes AS n KEY (id) LABEL node PROPERTIES (id)) EDGE TABLES (edges AS e KEY (id) SOURCE KEY (src) REFERENCES n (id) DESTINATION KEY (dst) REFERENCES n (id) LABEL edge PROPERTIES (id))"]);
    let nodes = writes(&fixture, &["INSERT INTO nodes VALUES (1), (2)"]);
    let edges = writes(&fixture, &["INSERT INTO edges VALUES (3, 1, 2)"]);
    let rename = writes(&fixture, &["ALTER PROPERTY GRAPH g RENAME TO renamed"]);
    let traversed = fixture.rows("SELECT * FROM GRAPH_TABLE (renamed MATCH (s IS node WHERE s.id = 1) -[IS edge]-> (t IS node) COLUMNS (t.id AS id)) AS result");
    let drop_graph = writes(&fixture, &["DROP PROPERTY GRAPH renamed"]);

    // Assert
    assert_buffered(&graph);
    assert_buffered(&nodes);
    assert_buffered(&edges);
    assert_buffered(&rename);
    assert_buffered(&drop_graph);
    assert_eq!(traversed, [[Value::Int64(2)]]);
}

#[test]
fn should_buffer_writes_to_indexed_column_tables() {
    // Arrange
    let fixture = sql_fixture(
        "buffered-column",
        &[
            "CREATE TABLE items (id BIGINT, amount BIGINT) WITH (storage = column_store)",
            "INSERT INTO items VALUES (1, 7)",
        ],
    );

    // Act
    let publication = writes(
        &fixture,
        &["CREATE INDEX items_column ON items USING column (amount) WITH (segment_size = 1)"],
    );
    let mutation = writes(&fixture, &["UPDATE items SET amount = 11 WHERE id = 1"]);

    // Assert
    assert_buffered(&publication);
    assert_buffered(&mutation);
    assert_eq!(
        fixture.rows("SELECT amount FROM items WHERE id = 1"),
        [[Value::Int64(11)]]
    );
}

#[test]
fn should_buffer_time_series_index_maintenance() {
    // Arrange
    let fixture = sql_fixture(
        "buffered-time-series",
        &[
            "CREATE TABLE events (tenant TEXT, event_at TIMESTAMP, amount BIGINT)",
            "INSERT INTO events VALUES ('a', '2026-01-01T00:00:00Z', 7)",
        ],
    );

    // Act
    let build = writes(&fixture, &["CREATE INDEX events_time ON events USING time_series (event_at) WITH (bucket_width = '1 hour', partition_by = tenant)"]);
    let event = writes(
        &fixture,
        &["INSERT INTO events VALUES ('a', '2026-01-01T02:00:00Z', 11)"],
    );

    // Assert
    assert_buffered(&build);
    assert_buffered(&event);
    assert_eq!(
        fixture.rows(
            "SELECT amount FROM events WHERE tenant = 'a' AND event_at >= '2026-01-01T01:00:00Z'"
        ),
        [[Value::Int64(11)]]
    );
}

#[test]
fn should_buffer_time_series_retention_over_rollups() {
    // Arrange
    let fixture = sql_fixture("buffered-retention", &[
        "CREATE TABLE events (tenant TEXT, event_at TIMESTAMP, amount BIGINT)",
        "INSERT INTO events VALUES ('a', '2026-01-01T00:00:00Z', 7), ('a', '2026-01-03T00:00:00Z', 11)",
    ]);

    // Act
    let rollup = writes(&fixture, &["CREATE ROLLUP hourly ON events USING time_bucket('1 hour', event_at) GROUP BY tenant AGGREGATES COUNT(*) AS total"]);
    let policy = writes(
        &fixture,
        &["CREATE RETENTION POLICY keep_recent ON events USING event_at RETAIN FOR '1 day'"],
    );
    let enforced = writes(
        &fixture,
        &["ENFORCE RETENTION POLICY keep_recent AT '2026-01-03T12:00:00Z'"],
    );
    let removed = writes(&fixture, &["DROP RETENTION POLICY keep_recent"]);

    // Assert
    assert_buffered(&rollup);
    assert_buffered(&policy);
    assert_buffered(&enforced);
    assert_buffered(&removed);
    assert_eq!(
        fixture.rows("SELECT amount FROM events"),
        [[Value::Int64(11)]]
    );
    assert_eq!(
        fixture.rows("SELECT total FROM __cassie_rollup_hourly"),
        [[Value::Int64(1)]]
    );
}

#[test]
fn should_buffer_hnsw_index_maintenance() {
    // Arrange
    let fixture = sql_fixture(
        "buffered-vector",
        &[
            "CREATE TABLE embeddings (id BIGINT, embedding VECTOR(3))",
            "INSERT INTO embeddings VALUES (1, '[0,1,0]'::vector)",
        ],
    );

    // Act
    let build = writes(&fixture, &["CREATE INDEX embeddings_vec ON embeddings USING hnsw (embedding vector_l2_ops) WITH (m = 4, ef_construction = 16)"]);
    let inserted = writes(
        &fixture,
        &["INSERT INTO embeddings VALUES (2, '[1,0,0]'::vector)"],
    );

    // Assert
    assert_buffered(&build);
    assert_buffered(&inserted);
    assert_eq!(
        fixture.rows("SELECT id FROM embeddings ORDER BY embedding <-> '[1,0,0]'::vector LIMIT 1"),
        [[Value::Int64(2)]]
    );
}

#[test]
fn should_buffer_ivfflat_index_maintenance() {
    // Arrange
    let fixture = sql_fixture(
        "buffered-ivfflat",
        &[
            "CREATE TABLE embeddings (id BIGINT, embedding VECTOR(3))",
            "INSERT INTO embeddings VALUES (1, '[0,1,0]'::vector), (2, '[1,0,0]'::vector)",
        ],
    );
    let nearest = "SELECT id FROM embeddings ORDER BY embedding <-> '[1,0,0]'::vector LIMIT 1";

    // Act
    let build = writes(&fixture, &["CREATE INDEX embeddings_vec ON embeddings USING ivfflat (embedding vector_l2_ops) WITH (lists = 1)"]);
    let before = fixture.rows(nearest);
    let updated = writes(
        &fixture,
        &["UPDATE embeddings SET embedding = '[-1,0,0]'::vector WHERE id = 2"],
    );
    let after_update = fixture.rows(nearest);
    let removed = writes(&fixture, &["DELETE FROM embeddings WHERE id = 1"]);

    // Assert
    assert_buffered(&build);
    assert_buffered(&updated);
    assert_buffered(&removed);
    assert_eq!(before, [[Value::Int64(2)]]);
    assert_eq!(after_update, [[Value::Int64(1)]]);
    assert_eq!(fixture.rows(nearest), [[Value::Int64(2)]]);
}
