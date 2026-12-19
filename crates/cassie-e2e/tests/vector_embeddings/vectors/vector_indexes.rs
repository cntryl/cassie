#![allow(unused_imports, dead_code)]
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, EmbeddingsRuntimeConfig, OpenAiRuntimeConfig};
use cassie::embeddings::{
    openai::OpenAiConfig, DistanceMetric, VectorIndexMetadata, VectorIndexRecord, VectorIndexType,
    DEFAULT_EMBEDDING_MODEL,
};
use cassie::rest;
use cassie::types::{DataType, FieldSchema, Schema, Value, Vector};
use cassie_storage::adapter::StorageFamily;
use cntryl_midge::{TransactionMode, WriteOptions};

use super::support_sql as support;
use support::*;

fn assert_f64_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= f64::EPSILON,
        "expected {actual} to equal {expected}"
    );
}

#[test]
fn should_explain_vector_prefilter_for_indexed_equality_filter() {
    // Arrange
    let path = data_dir("explain_vector_prefilter_indexed");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        let session = cassie.create_session("tester", None);

        cassie
            .execute_sql(
                &session,
                "CREATE TABLE sql_explain_vector_prefilter_indexed (status TEXT, embedding VECTOR(2), title TEXT)",
                vec![],
            )
            .unwrap();
        cassie
            .execute_sql(
                &session,
                "CREATE INDEX sql_explain_vector_prefilter_status_idx ON sql_explain_vector_prefilter_indexed USING btree (status)",
                vec![],
            )
            .unwrap();
        cassie
            .midge
            .put_document(
                "sql_explain_vector_prefilter_indexed",
                Some("d1".to_string()),
                serde_json::json!({"status": "approved", "embedding": [1.0, 0.0], "title": "alpha"}),
            )
            .unwrap();

        // Act
        let result = cassie
            .execute_sql(
                &session,
                "EXPLAIN SELECT id, vector_distance(embedding, '[1,0]') AS distance FROM sql_explain_vector_prefilter_indexed WHERE status = 'approved' ORDER BY distance ASC LIMIT 1",
                vec![],
            )
            .unwrap();

        // Assert
        let Value::String(plan) = &result.rows()[0][0] else {
            panic!("expected textual plan");
        };
        assert!(plan.contains("prefilter=index=sql_explain_vector_prefilter_status_idx"));
        assert!(plan.contains("index_aware=true"));

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_apply_vector_metadata_prefilter_for_supported_predicates() {
    // Arrange
    let path = data_dir("vector_prefilter_supported_predicates");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        let session = cassie.create_session("tester", None);

        cassie
            .execute_sql(
                &session,
                "CREATE TABLE sql_vector_prefilter_supported_predicates (status TEXT, rating INT, category TEXT, archived_at TEXT, embedding VECTOR(2))",
                vec![],
            )
            .unwrap();
        cassie
            .midge
            .put_document(
                "sql_vector_prefilter_supported_predicates",
                Some("d1".to_string()),
                serde_json::json!({"status": "approved", "rating": 5, "category": "alpha", "embedding": [1.0, 0.0]}),
            )
            .unwrap();
        cassie
            .midge
            .put_document(
                "sql_vector_prefilter_supported_predicates",
                Some("d2".to_string()),
                serde_json::json!({"status": "approved", "rating": 5, "category": "alpha", "archived_at": null, "embedding": [1.0, 0.0]}),
            )
            .unwrap();
        cassie
            .midge
            .put_document(
                "sql_vector_prefilter_supported_predicates",
                Some("d3".to_string()),
                serde_json::json!({"status": "approved", "rating": 3, "category": "alpha", "archived_at": null, "embedding": [2.0, 0.0]}),
            )
            .unwrap();
        cassie
            .midge
            .put_document(
                "sql_vector_prefilter_supported_predicates",
                Some("d4".to_string()),
                serde_json::json!({"status": "pending", "rating": 5, "category": "alpha", "archived_at": null, "embedding": [1.0, 0.0]}),
            )
            .unwrap();

        // Act
        let result = cassie
            .execute_sql(
                &session,
                "SELECT id, vector_distance(embedding, '[1,0]') AS distance FROM sql_vector_prefilter_supported_predicates WHERE (status = 'approved') AND (rating BETWEEN 4 AND 6) AND (category IN ('alpha', 'beta')) AND archived_at IS NULL ORDER BY distance ASC LIMIT 2",
                vec![],
            )
            .unwrap();

        // Assert
        assert_eq!(result.rows().len(), 2);
        assert_eq!(result.rows()[0][0], Value::String("d1".to_string()));
        assert_eq!(result.rows()[1][0], Value::String("d2".to_string()));
        assert!(matches!(result.rows()[0][1], Value::Float64(value) if value == 0.0));
        assert!(matches!(result.rows()[1][1], Value::Float64(value) if value == 0.0));

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_fall_back_for_unsupported_vector_metadata_predicate_without_changing_results() {
    // Arrange
    let path = data_dir("vector_prefilter_unsupported_predicate");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        let session = cassie.create_session("tester", None);

        cassie
            .execute_sql(
                &session,
                "CREATE TABLE sql_vector_prefilter_unsupported_predicate (status TEXT, embedding VECTOR(2))",
                vec![],
            )
            .unwrap();
        cassie
            .midge
            .put_document(
                "sql_vector_prefilter_unsupported_predicate",
                Some("d1".to_string()),
                serde_json::json!({"status": "approved", "embedding": [1.0, 0.0]}),
            )
            .unwrap();
        cassie
            .midge
            .put_document(
                "sql_vector_prefilter_unsupported_predicate",
                Some("d2".to_string()),
                serde_json::json!({"status": "pending", "embedding": [0.0, 1.0]}),
            )
            .unwrap();

        // Act
        let explain = cassie
            .execute_sql(
                &session,
                "EXPLAIN SELECT id, vector_distance(embedding, '[1,0]') AS distance FROM sql_vector_prefilter_unsupported_predicate WHERE lower(status) = 'approved' ORDER BY distance ASC LIMIT 1",
                vec![],
            )
            .unwrap();
        let result = cassie
            .execute_sql(
                &session,
                "SELECT id, vector_distance(embedding, '[1,0]') AS distance FROM sql_vector_prefilter_unsupported_predicate WHERE lower(status) = 'approved' ORDER BY distance ASC LIMIT 1",
                vec![],
            )
            .unwrap();

        // Assert
        let Value::String(plan) = &explain.rows()[0][0] else {
            panic!("expected textual plan");
        };
        assert!(plan.contains("prefilter=fallback=unsupported metadata predicate"));
        assert_eq!(result.rows().len(), 1);
        assert_eq!(result.rows()[0][0], Value::String("d1".to_string()));

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_explain_hybrid_prefilter_for_indexed_equality_filter() {
    // Arrange
    let path = data_dir("explain_hybrid_prefilter_indexed");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        let session = cassie.create_session("tester", None);

        cassie
            .execute_sql(
                &session,
                "CREATE TABLE sql_explain_hybrid_prefilter_indexed (status TEXT, body TEXT, embedding VECTOR(2))",
                vec![],
            )
            .unwrap();
        cassie
            .execute_sql(
                &session,
                "CREATE INDEX sql_explain_hybrid_prefilter_status_idx ON sql_explain_hybrid_prefilter_indexed USING btree (status)",
                vec![],
            )
            .unwrap();
        cassie
            .midge
            .put_document(
                "sql_explain_hybrid_prefilter_indexed",
                Some("d1".to_string()),
                serde_json::json!({"status": "approved", "body": "red", "embedding": [1.0, 0.0]}),
            )
            .unwrap();

        // Act
        let result = cassie
            .execute_sql(
                &session,
                "EXPLAIN SELECT id, hybrid_score(search_score(body, 'red'), vector_score(embedding, '[1,0]')) AS score FROM sql_explain_hybrid_prefilter_indexed WHERE status = 'approved' ORDER BY score DESC LIMIT 1",
                vec![],
            )
            .unwrap();

        // Assert
        let Value::String(plan) = &result.rows()[0][0] else {
            panic!("expected textual plan");
        };
        assert!(plan.contains("prefilter=index=sql_explain_hybrid_prefilter_status_idx"));
        assert!(plan.contains("index_aware=true"));

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_reject_vector_index_when_embedding_dimensions_mismatch() {
    // Arrange
    let path = data_dir("vector_index_embedding_dimension_mismatch");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE vector_index_embedding_dimension_mismatch (content TEXT, embedding VECTOR(3))",
                vec![],
            )
            .unwrap();

        // Act
        let created = cassie
            .execute_sql(
                &session,
                "CREATE INDEX vector_index_embedding_dimension_mismatch_idx ON vector_index_embedding_dimension_mismatch USING vector (embedding) WITH (source_field = content)",
                vec![],
            );

        // Assert
        assert!(created.is_err());
        assert!(created
            .unwrap_err()
            .to_string()
            .contains("embedding dimension mismatch"));

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_reject_vector_components_outside_f32_range_on_write() {
    // Arrange
    let path = data_dir("vector_component_outside_f32_range");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
            let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
            crate::support_sql::install_vector_extension(&cassie);
            cassie.startup().unwrap();
            let session = cassie.create_session("tester", None);
            cassie
                .execute_sql(
                    &session,
                    "CREATE TABLE vector_component_outside_f32_range (doc_id TEXT, embedding VECTOR(3))",
                    vec![],
                )
                .unwrap();
            let collection = canonical_test_collection(&cassie, "vector_component_outside_f32_range");

            // Act
            let overflow = cassie.midge.put_document(
                &collection,
                Some("row-1".to_string()),
                serde_json::json!({"doc_id": "row-1", "embedding": [1e40, 0.0, 0.0]}),
            );
            let negative_overflow = cassie.midge.put_document(
                &collection,
                Some("row-2".to_string()),
                serde_json::json!({"doc_id": "row-2", "embedding": [-1e40, 0.0, 0.0]}),
            );

            // Assert
            assert!(overflow.is_err(), "1e40 component must be rejected on write");
            assert!(
                negative_overflow.is_err(),
                "-1e40 component must be rejected on write"
            );
            assert!(matches!(
                cassie.midge.get_document(&collection, "row-1"),
                Ok(None)
            ));
            assert!(matches!(
                cassie.midge.get_document(&collection, "row-2"),
                Ok(None)
            ));

            let _ = std::fs::remove_dir_all(path);
        });
}

#[test]
fn should_hydrate_hnsw_vector_index_options_after_restart() {
    // Arrange
    use_local_storage();
    let path = data_dir("hnsw_vector_index_options");
    {
        let cassie =
            Cassie::new_with_data_dir_and_config(&path, openai_runtime_for_vectors()).unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE sql_hnsw_vector_index_options (content TEXT, embedding VECTOR(1536))",
                vec![],
            )
            .unwrap();
        cassie
            .execute_sql(
                &session,
                "CREATE INDEX sql_hnsw_vector_index_options_idx ON sql_hnsw_vector_index_options USING vector (embedding) WITH (source_field = content, metric = l2, index_type = hnsw, m = 12, ef_construction = 96, ef_search = 48)",
                vec![],
            )
            .unwrap();
    }

    // Act
    let restarted =
        Cassie::new_with_data_dir_and_config(&path, openai_runtime_for_vectors()).unwrap();
    restarted.startup().unwrap();
    let index = restarted
        .catalog
        .get_vector_index("sql_hnsw_vector_index_options", "embedding")
        .expect("hnsw vector index should hydrate");

    // Assert
    assert_eq!(index.metadata.index_type, VectorIndexType::Hnsw);
    let hnsw = index.metadata.hnsw.expect("hnsw options");
    assert_eq!(hnsw.m, 12);
    assert_eq!(hnsw.ef_construction, 96);
    assert_eq!(hnsw.ef_search, 48);

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_reject_family_specific_sql_vector_index_options() {
    // Arrange
    let path = data_dir("sql_vector_index_family_options");
    let cassie = Cassie::new_in_memory_with_config(openai_runtime_for_vectors()).unwrap();
    crate::support_sql::install_vector_extension(&cassie);
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE sql_vector_index_family_options (content TEXT, embedding VECTOR(1536))",
            vec![],
        )
        .unwrap();
    let cases = [
        (
            "CREATE INDEX sql_vector_index_family_options_brute_idx ON sql_vector_index_family_options USING vector (embedding) WITH (source_field = content, index_type = bruteforce, m = 12)",
            "vector index option 'm' requires index_type 'hnsw'",
        ),
        (
            "CREATE INDEX sql_vector_index_family_options_hnsw_idx ON sql_vector_index_family_options USING vector (embedding) WITH (source_field = content, index_type = hnsw, lists = 2)",
            "vector index option 'lists' requires index_type 'ivfflat'",
        ),
        (
            "CREATE INDEX sql_vector_index_family_options_ivf_idx ON sql_vector_index_family_options USING vector (embedding) WITH (source_field = content, index_type = ivfflat, ef_search = 64)",
            "vector index option 'ef_search' requires index_type 'hnsw'",
        ),
    ];

    for (sql, expected) in cases {
        // Act
        let error = cassie
            .execute_sql(&session, sql, vec![])
            .expect_err("wrong-family vector option should fail");

        // Assert
        assert!(
            error.to_string().contains(expected),
            "expected '{expected}' in {error}"
        );
    }

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rebuild_normalized_vector_sidecars_after_sql_writes() {
    // Arrange
    let path = data_dir("normalized_sidecar_sql_rebuild");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE normalized_sidecar_sql_rebuild (title TEXT, embedding VECTOR(3))",
                vec![],
            )
            .unwrap();
        let collection = canonical_test_collection(&cassie, "normalized_sidecar_sql_rebuild");

        let row_id = match &cassie
            .execute_sql(
                &session,
                "INSERT INTO normalized_sidecar_sql_rebuild (title, embedding) VALUES ('alpha', $1) RETURNING _id",
                vec![Value::Vector(Vector::new(vec![3.0, 4.0, 0.0]))],
            )
            .unwrap()
            .rows()[0][0]
        {
            Value::String(id) => id.clone(),
            other => panic!("expected string row id, got {other:?}"),
        };
        cassie
            .execute_sql(
                &session,
                "UPDATE normalized_sidecar_sql_rebuild SET embedding = $1 WHERE title = 'alpha'",
                vec![Value::Vector(Vector::new(vec![0.0, 0.0, 5.0]))],
            )
            .unwrap();

        let vector_index = VectorIndexRecord {
            collection: collection.clone(),
            field: "embedding".to_string(),
            source_field: "title".to_string(),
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
        };

        // Act
        cassie.midge.put_vector_index(vector_index.clone()).unwrap();
        let stored = cassie
            .midge
            .get_normalized_vector(&collection, "embedding", &row_id)
            .unwrap()
            .unwrap();

        clear_normalized_sidecars(&cassie, &collection, "embedding");
        assert!(
            cassie
                .midge
                .get_normalized_vector(&collection, "embedding", &row_id)
                .unwrap()
                .is_none()
        );

        cassie
            .midge
            .rebuild_normalized_vectors_for_index(&vector_index)
            .unwrap();
        let rebuilt = cassie
            .midge
            .get_normalized_vector(&collection, "embedding", &row_id)
            .unwrap()
            .unwrap();

        // Assert
        assert_eq!(stored.collection, collection);
        assert_eq!(stored.field, "embedding");
        assert_eq!(stored.id, row_id);
        assert_eq!(stored.dimensions, 3);
        assert_eq!(stored.metric, DistanceMetric::Cosine);
        assert!(stored.payload_available);
        assert_eq!(stored.normalization_version, 1);
        assert_eq!(stored.values, vec![0.0, 0.0, 1.0]);
        assert_f64_close(stored.magnitude, 5.0);
        assert_eq!(rebuilt.values, stored.values);
        assert_f64_close(rebuilt.magnitude, stored.magnitude);

        let _ = std::fs::remove_dir_all(path);
    });
}

// Merged from tests/rest_vector_indexes.rs to cut a separate test binary.
#[test]
fn should_reject_family_specific_rest_vector_index_options() {
    // Arrange
    let path = data_dir("rest_vector_index_family_options");
    let cassie = Cassie::new_in_memory_with_config(openai_runtime_for_vectors()).unwrap();
    crate::support_sql::install_vector_extension(&cassie);
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE rest_vector_index_family_options (content TEXT, embedding VECTOR(1536))",
            vec![],
        )
        .unwrap();
    let cases = [
        (
            serde_json::json!({
                "kind": "vector",
                "field": "embedding",
                "options": {
                    "source_field": "content",
                    "index_type": "bruteforce",
                    "m": "12"
                }
            }),
            "vector index option 'm' requires index_type 'hnsw'",
        ),
        (
            serde_json::json!({
                "kind": "vector",
                "field": "embedding",
                "options": {
                    "source_field": "content",
                    "index_type": "hnsw",
                    "lists": "2"
                }
            }),
            "vector index option 'lists' requires index_type 'ivfflat'",
        ),
        (
            serde_json::json!({
                "kind": "vector",
                "field": "embedding",
                "options": {
                    "source_field": "content",
                    "index_type": "ivfflat",
                    "ef_search": "64"
                }
            }),
            "vector index option 'ef_search' requires index_type 'hnsw'",
        ),
    ];

    for (body, expected) in cases {
        // Act
        let error = rest::indexes::create(
            &cassie,
            "rest_vector_index_family_options",
            body.to_string().as_bytes(),
        )
        .expect_err("wrong-family vector option should fail");

        // Assert
        assert!(
            error.to_string().contains(expected),
            "expected '{expected}' in {error}"
        );
    }

    let _ = std::fs::remove_dir_all(path);
}
