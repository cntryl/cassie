use cassie::app::Cassie;
use cassie::embeddings::{DistanceMetric, VectorIndexMetadata, VectorIndexRecord, VectorIndexType};
use cassie::types::{Value, Vector};

use super::support_metrics as support;
use support::*;

type MetricsValue = serde_json::Value;

fn seed_capacity_fixture(cassie: &Cassie, session: &cassie::app::CassieSession) {
    cassie
        .execute_sql(
            session,
            "CREATE TABLE metrics_capacity_docs (title TEXT, body TEXT, embedding VECTOR(3))",
            vec![],
        )
        .unwrap();
    let collection = cassie
        .catalog
        .get_schema("metrics_capacity_docs")
        .expect("catalog collection")
        .collection;
    cassie
        .execute_sql(
            session,
            "INSERT INTO metrics_capacity_docs (title, body, embedding) VALUES ('alpha', 'one two', $1)",
            vec![Value::Vector(Vector::new(vec![3.0, 4.0, 0.0]))],
        )
        .unwrap();
    cassie
        .execute_sql(
            session,
            "CREATE INDEX metrics_capacity_title_idx ON metrics_capacity_docs USING btree (title)",
            vec![],
        )
        .unwrap();
    cassie
        .execute_sql(
            session,
            "CREATE INDEX metrics_capacity_body_idx ON metrics_capacity_docs USING fulltext (body)",
            vec![],
        )
        .unwrap();
    cassie
        .execute_sql(
            session,
            "CREATE INDEX metrics_capacity_column_idx ON metrics_capacity_docs USING column (title, body) WITH (segment_size = 1)",
            vec![],
        )
        .unwrap();
    cassie
        .midge
        .put_vector_index(VectorIndexRecord {
            collection,
            field: "embedding".to_string(),
            source_field: "body".to_string(),
            metadata: VectorIndexMetadata {
                provider: "manual".to_string(),
                model: "manual".to_string(),
                dimensions: 3,
                metric: DistanceMetric::Cosine,
                index_type: VectorIndexType::BruteForce,
                hnsw: None,
                hnsw_graph: None,
                ivfflat: None,
                ivfflat_training: None,
            },
        })
        .unwrap();
}

fn assert_capacity_metadata(capacity: &MetricsValue) {
    assert_eq!(capacity["advisory"], true);
    assert_eq!(capacity["local_only"], true);
    assert_eq!(capacity["persisted_metadata"], false);
    assert!(capacity["total_bytes"].as_u64().unwrap() > 0);
}

fn assert_capacity_families(capacity: &MetricsValue) {
    assert_eq!(capacity["families"]["schema"]["supported"], true);
    assert_eq!(capacity["families"]["data"]["supported"], true);
    assert_eq!(capacity["families"]["temp"]["supported"], true);
    assert_eq!(capacity["families"]["default"]["supported"], true);
    assert!(
        capacity["families"]["schema"]["total_bytes"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(
        capacity["families"]["data"]["total_bytes"]
            .as_u64()
            .unwrap()
            > 0
    );
}

fn assert_capacity_categories(capacity: &MetricsValue) {
    for category in [
        "row_blobs",
        "scalar_indexes",
        "fulltext",
        "vector_sidecars",
        "column_batches",
        "projection_metadata",
        "temp_artifacts",
        "other",
    ] {
        assert_eq!(capacity["categories"][category]["supported"], true);
        assert!(capacity["categories"][category]["total_bytes"]
            .as_u64()
            .is_some());
    }

    for category in [
        "row_blobs",
        "scalar_indexes",
        "fulltext",
        "vector_sidecars",
        "column_batches",
    ] {
        assert!(
            capacity["categories"][category]["total_bytes"]
                .as_u64()
                .unwrap()
                > 0
        );
    }
}

#[test]
fn should_report_local_capacity_bytes_by_category() {
    // Arrange
    let path = data_dir("category-bytes");
    let path_for_cleanup = path.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async move {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        seed_capacity_fixture(&cassie, &session);

        // Act
        let report = cassie.midge.capacity_report(None).expect("capacity");
        let capacity = &serde_json::json!(report);

        // Assert
        assert_capacity_metadata(capacity);
        assert_capacity_families(capacity);
        assert_capacity_categories(capacity);
    });

    let _ = std::fs::remove_dir_all(path_for_cleanup);
}

/// What creating a vector index adds to the capacity report.
struct IndexGrowth {
    sidecar_bytes: u64,
    other_bytes: u64,
    /// The stored bytes of the index, as its own diagnostics count them.
    stored: MetricsValue,
}

fn growth_of_a_vector_index(method: &str, options: &str) -> IndexGrowth {
    let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
    crate::support_sql::install_vector_extension(&cassie);
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    let execute = |sql: &str| {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    };
    execute("CREATE TABLE capacity_vectors (id INT PRIMARY KEY, embedding VECTOR(3))");
    for id in 1..=40 {
        execute(&format!(
            "INSERT INTO capacity_vectors VALUES ({id}, '[{id},1,0]')"
        ));
    }
    let bytes = |category: &str| {
        let report = cassie.midge.capacity_report(None).expect("capacity");
        report.categories[category].total_bytes
    };
    let (sidecars, other) = (bytes("vector_sidecars"), bytes("other"));
    execute(&format!(
        "CREATE INDEX capacity_vectors_idx ON capacity_vectors USING {method} \
         (embedding vector_l2_ops) WITH ({options})"
    ));
    IndexGrowth {
        sidecar_bytes: bytes("vector_sidecars") - sidecars,
        other_bytes: bytes("other").saturating_sub(other),
        stored: cassie
            .midge
            .vector_index_artifact_footprint_for_diagnostics("capacity_vectors", "embedding")
            .expect("footprint"),
    }
}

fn assert_counted_as_vector_sidecars(growth: &IndexGrowth, state: &str) {
    let stored = |name: &str| growth.stored[name].as_u64().expect("stored bytes");
    assert!(stored(state) > 0);
    assert!(
        growth.sidecar_bytes >= stored("total_bytes"),
        "vector_sidecars grew by {} for {}",
        growth.sidecar_bytes,
        growth.stored
    );
    assert!(
        growth.other_bytes < stored(state),
        "other grew by {} for {}",
        growth.other_bytes,
        growth.stored
    );
}

/// Refs #2917.
#[test]
fn should_count_hnsw_state_as_vector_sidecars() {
    // Arrange
    let (method, options) = ("hnsw", "m = 4, ef_construction = 16");

    // Act
    let growth = growth_of_a_vector_index(method, options);

    // Assert
    assert_counted_as_vector_sidecars(&growth, "graph_node_bytes");
}

/// Refs #2917.
#[test]
fn should_count_ivfflat_state_as_vector_sidecars() {
    // Arrange
    let (method, options) = ("ivfflat", "lists = 2");

    // Act
    let growth = growth_of_a_vector_index(method, options);

    // Assert
    assert_counted_as_vector_sidecars(&growth, "membership_bytes");
}
