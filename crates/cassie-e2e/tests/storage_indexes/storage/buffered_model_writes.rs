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
fn should_buffer_default_row_inserts_through_transaction_and_autocommit() {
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
fn should_buffer_graph_registration_and_mapped_node_and_edge_writes() {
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

    // Assert
    assert_buffered(&graph);
    assert_buffered(&nodes);
    assert_buffered(&edges);
    assert_eq!(fixture.rows("SELECT * FROM GRAPH_TABLE (g MATCH (s IS node WHERE s.id = 1) -[IS edge]-> (t IS node) COLUMNS (t.id AS id)) AS result"), [[Value::Int64(2)]]);
}

#[test]
fn should_buffer_column_table_writes_and_column_index_publication() {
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
fn should_buffer_time_series_index_build_and_indexed_event_insert() {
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
fn should_buffer_vector_index_build_and_indexed_embedding_insert() {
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
