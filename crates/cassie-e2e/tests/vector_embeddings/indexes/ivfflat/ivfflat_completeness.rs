use super::support_sql as support;

use cassie::app::Cassie;
use cassie::embeddings::{
    DistanceMetric, IvfFlatIndexOptions, VectorIndexMetadata, VectorIndexRecord, VectorIndexType,
};
use cassie::types::{DataType, FieldSchema, Schema, Value};
use cassie_storage::adapter::StorageFamily;
use cntryl_midge::{TransactionMode, WriteOptions};

use support::{data_dir, use_local_storage};

fn seed_ivfflat(cassie: &Cassie, collection: &str) {
    let schema = Schema {
        fields: vec![
            FieldSchema {
                name: "content".to_string(),
                data_type: DataType::Text,
                nullable: true,
            },
            FieldSchema {
                name: "embedding".to_string(),
                data_type: DataType::Vector(Some(3)),
                nullable: true,
            },
        ],
    };
    cassie
        .midge
        .create_collection(collection, schema.clone())
        .expect("create collection");
    cassie.register_collection(
        collection,
        schema
            .fields
            .iter()
            .map(|field| (field.name.clone(), field.data_type.clone()))
            .collect(),
    );
    for (id, embedding) in [
        ("near", [1.0, 0.0, 0.0]),
        ("middle", [0.5, 0.5, 0.0]),
        ("far", [-1.0, 0.0, 0.0]),
    ] {
        cassie
            .midge
            .put_document(
                collection,
                Some(id.to_string()),
                serde_json::json!({"content": id, "embedding": embedding}),
            )
            .expect("put vector document");
    }
    cassie
        .midge
        .put_vector_index(VectorIndexRecord {
            collection: collection.to_string(),
            field: "embedding".to_string(),
            source_field: "content".to_string(),
            metadata: VectorIndexMetadata {
                provider: "manual".to_string(),
                model: "manual".to_string(),
                dimensions: 3,
                metric: DistanceMetric::L2,
                index_type: VectorIndexType::IvfFlat,
                hnsw: None,
                hnsw_graph: None,
                ivfflat: Some(IvfFlatIndexOptions {
                    version: 1,
                    lists: 2,
                    probes: 2,
                    training_sample_size: 3,
                    training_seed: 17,
                }),
                ivfflat_training: None,
            },
        })
        .expect("put IVFFlat index");
}

fn remove_one_membership(cassie: &Cassie, collection: &str) {
    let prefix = cassie
        .midge
        .ivfflat_membership_prefix_for_diagnostics(collection, "embedding")
        .expect("membership prefix");
    let key = cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .expect("membership scan")
        .into_iter()
        .next()
        .expect("persisted membership")
        .0;
    let mut tx = cassie
        .midge
        .data_tx(TransactionMode::ReadWrite)
        .expect("data transaction");
    tx.delete(key).expect("delete membership");
    tx.commit(WriteOptions::strict())
        .expect("commit membership corruption");
}

fn execute_top_k(cassie: &Cassie, collection: &str) -> cassie_runtime::QueryResult {
    cassie
            .execute_sql(
                &cassie.create_session("tester", None),
                &format!(
                    "SELECT id, vector_distance(embedding, '[1,0,0]') AS distance FROM {collection} ORDER BY distance ASC LIMIT 1"
                ),
                vec![],
            )
            .expect("execute exact fallback query")
}

fn assert_exact_fallback(cassie: &Cassie, collection: &str, expected_reason: &str) {
    let before = cassie.metrics();
    let result = execute_top_k(cassie, collection);
    let after = cassie.metrics();

    assert_eq!(result.rows()[0][0], Value::String("near".to_string()));
    assert_eq!(
        after["vector"]["ivfflat_fallbacks"].as_u64().unwrap()
            - before["vector"]["ivfflat_fallbacks"].as_u64().unwrap(),
        1
    );
    assert_eq!(
        after["vector"]["last_fallback_reason"].as_str(),
        Some(expected_reason)
    );
}

#[test]
fn should_fallback_exactly_given_missing_membership_in_probed_ivfflat_list() {
    // Arrange
    let path = data_dir("ivfflat_missing_probed_membership");
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    crate::support_sql::install_vector_extension(&cassie);
    let collection = "ivfflat_missing_probed_membership";
    seed_ivfflat(&cassie, collection);
    remove_one_membership(&cassie, collection);

    // Act
    assert_exact_fallback(&cassie, collection, "stale-list-membership");

    // Assert
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_fallback_exactly_given_corrupt_ivfflat_list_count() {
    // Arrange
    let path = data_dir("ivfflat_corrupt_list_count");
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    crate::support_sql::install_vector_extension(&cassie);
    let collection = "ivfflat_corrupt_list_count";
    seed_ivfflat(&cassie, collection);
    let mut state = cassie
        .midge
        .get_vector_index_state(collection, "embedding")
        .expect("read vector state")
        .expect("persisted vector state");
    state
        .ivfflat_training
        .as_mut()
        .expect("IVFFlat training")
        .list_sizes[0] += 1;
    cassie
        .midge
        .put_vector_index_state(collection, "embedding", state)
        .expect("persist corrupt list count");

    // Act
    assert_exact_fallback(&cassie, collection, "stale-list-sizes");

    // Assert
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rebuild_incomplete_ivfflat_membership_on_restart() {
    // Arrange
    use_local_storage();
    let path = data_dir("ivfflat_restart_rebuild");
    let collection = "ivfflat_restart_rebuild";
    {
        let cassie = Cassie::new_with_data_dir(&path).expect("create Cassie");
        crate::support_sql::install_vector_extension(&cassie);
        seed_ivfflat(&cassie, collection);
        remove_one_membership(&cassie, collection);
    }
    let restarted = Cassie::new_with_data_dir(&path).expect("reopen Cassie");

    // Act
    restarted.startup().expect("repair startup");
    let before = restarted.metrics();
    let result = execute_top_k(&restarted, collection);
    let after = restarted.metrics();

    // Assert
    assert_eq!(result.rows()[0][0], Value::String("near".to_string()));
    assert_eq!(
        after["vector"]["ivfflat_fallbacks"].as_u64().unwrap()
            - before["vector"]["ivfflat_fallbacks"].as_u64().unwrap(),
        0
    );
    assert_eq!(
        after["vector"]["ivfflat_executions"].as_u64().unwrap()
            - before["vector"]["ivfflat_executions"].as_u64().unwrap(),
        1
    );
    let prefix = restarted
        .midge
        .ivfflat_membership_prefix_for_diagnostics(collection, "embedding")
        .expect("membership prefix");
    let observed_memberships = restarted
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .expect("membership scan")
        .len();
    let (_, expected_memberships) = restarted
        .midge
        .get_ivfflat_training_manifest(collection, "embedding")
        .expect("read manifest")
        .expect("persisted manifest");
    assert_eq!(observed_memberships, expected_memberships);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rebuild_unsupported_ivfflat_training_version_on_restart() {
    // Arrange
    use_local_storage();
    let path = data_dir("ivfflat_version_rebuild");
    let collection = "ivfflat_version_rebuild";
    {
        let cassie = Cassie::new_with_data_dir(&path).expect("create Cassie");
        crate::support_sql::install_vector_extension(&cassie);
        seed_ivfflat(&cassie, collection);
        let mut state = cassie
            .midge
            .get_vector_index_state(collection, "embedding")
            .expect("read vector state")
            .expect("persisted vector state");
        state
            .ivfflat_training
            .as_mut()
            .expect("IVFFlat training")
            .version = 1;
        cassie
            .midge
            .put_vector_index_state(collection, "embedding", state)
            .expect("persist old training version");
    }
    let restarted = Cassie::new_with_data_dir(&path).expect("reopen Cassie");

    // Act
    restarted.startup().expect("repair startup");
    let (training, _) = restarted
        .midge
        .get_ivfflat_training_manifest(collection, "embedding")
        .expect("read repaired manifest")
        .expect("repaired manifest");

    // Assert
    assert_eq!(training.version, 2);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_reject_corrupt_membership_key_when_hydrating_ivfflat_state() {
    // Arrange
    let path = data_dir("ivfflat_corrupt_membership_key");
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    crate::support_sql::install_vector_extension(&cassie);
    let collection = "ivfflat_corrupt_membership_key";
    seed_ivfflat(&cassie, collection);
    let mut corrupt_key = cassie
        .midge
        .ivfflat_membership_prefix_for_diagnostics(collection, "embedding")
        .expect("membership prefix");
    corrupt_key.extend_from_slice(b"truncated");
    cassie
        .midge
        .raw_put(StorageFamily::Data, &corrupt_key, &[])
        .expect("inject corrupt membership key");

    // Act
    let error = cassie
        .midge
        .get_vector_index(collection, "embedding")
        .expect_err("corrupt membership key must fail hydration");

    // Assert
    assert!(error.to_string().contains("invalid IVFFlat membership key"));
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_validate_healthy_ivfflat_without_retaining_all_normalized_rows() {
    // Arrange
    use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
    let cassie = crate::support_sql::new_in_memory_cassie().expect("memory instance");
    let collection = "ivfflat_bounded_restart";
    seed_ivfflat(&cassie, collection);
    let cancellation = RequestCancellation::new();
    let interruption = Interruption::new(None, &cancellation);
    let tiny = RequestMemory::new(1);
    let bounded = RequestMemory::new(32 * 1024);
    let before = cassie.midge.vector_index_maintenance_metrics();

    // Act
    let refused = cassie.midge.reconcile_ivfflat_indexes(
        &cassie_storage::adapter::StorageRequestContext::new(None, interruption, &tiny),
    );
    cassie
        .midge
        .reconcile_ivfflat_indexes(&cassie_storage::adapter::StorageRequestContext::new(
            None,
            interruption,
            &bounded,
        ))
        .expect("healthy bounded validation");

    // Assert
    assert!(refused
        .expect_err("tiny budget must refuse")
        .to_string()
        .contains("memory"));
    assert_eq!(tiny.current_bytes(), 0);
    assert_eq!(bounded.current_bytes(), 0);
    assert!(bounded.peak_bytes() > 0);
    assert_eq!(cassie.midge.vector_index_maintenance_metrics(), before);
}

#[test]
fn should_validate_ivfflat_after_writes_leave_unchanged_vectors_at_prior_generations() {
    // Arrange
    use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
    let cassie = crate::support_sql::new_in_memory_cassie().expect("memory instance");
    crate::support_sql::install_vector_extension(&cassie);
    let collection = "ivfflat_mixed_generations";
    seed_ivfflat(&cassie, collection);
    cassie
        .midge
        .put_document(
            collection,
            Some("new".to_owned()),
            serde_json::json!({"content": "new", "embedding": [0.0, 0.0, 1.0]}),
        )
        .expect("add one vector with an incremental write");
    let original_vectors = cassie
        .midge
        .list_normalized_vectors(collection, "embedding")
        .expect("read current normalized vectors");
    let original_sequence = cassie
        .midge
        .native_memory_diagnostics()
        .expect("sequence before restart verification")
        .runtime
        .current_sequence;
    let cancellation = RequestCancellation::new();
    let interruption = Interruption::new(None, &cancellation);
    let bounded = RequestMemory::new(32 * 1024);

    // Act
    let result = cassie.midge.reconcile_ivfflat_indexes(
        &cassie_storage::adapter::StorageRequestContext::new(None, interruption, &bounded),
    );
    let observed_sequence = cassie
        .midge
        .native_memory_diagnostics()
        .expect("sequence after restart verification")
        .runtime
        .current_sequence;

    // Assert
    assert_eq!(original_vectors.len(), 4);
    let inserted_generation = original_vectors
        .iter()
        .find(|record| record.id == "new")
        .expect("new vector")
        .built_generation;
    assert!(original_vectors
        .iter()
        .any(|record| record.built_generation < inserted_generation));
    result.expect("validate incrementally maintained index");
    assert_eq!(bounded.current_bytes(), 0);
    assert!(bounded.peak_bytes() > 0);
    assert_eq!(
        observed_sequence, original_sequence,
        "healthy verification must not repair the index"
    );
    assert_eq!(
        execute_top_k(&cassie, collection).rows()[0][0],
        Value::String("near".to_string())
    );
}
