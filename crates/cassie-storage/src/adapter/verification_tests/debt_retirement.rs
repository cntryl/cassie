//! Exact debt ownership during the eager buffered SQL hash publication.

use super::{FieldSchema, Midge, Schema, BEFORE_REPLAYABLE_ROOT_COMMIT};
use crate::adapter::maintenance::PROJECTION_HASH_ARTIFACT;
use crate::adapter::{
    set_document_write_storage_failures, CassieError, DocumentWriteBatchOptions,
    DocumentWriteBatchReport, DocumentWriteOp, DocumentWriteStorageFailure,
};
use cassie_core::types::DataType;
use std::sync::Arc;

fn fixture() -> (Arc<Midge>, String, u64, u64) {
    let midge = Arc::new(Midge::new_in_memory("postgres").expect("memory fixture"));
    let collection = midge.canonical_collection_name("eager_hash_debt");
    midge
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_owned(),
                    data_type: DataType::Int,
                    nullable: false,
                }],
            },
        )
        .expect("create source");
    midge
        .put_document(
            &collection,
            Some("row".to_owned()),
            serde_json::json!({"value": 1}),
        )
        .expect("publish source row");
    let relation = midge
        .row_schema(&collection)
        .expect("row schema")
        .relation_id;
    let generation = midge
        .collection_generation(&collection)
        .expect("generation");
    (midge, collection, relation, generation)
}

fn write_hash_debt(midge: &Midge, collection: &str, generation: u64) {
    let mut tx = midge
        .begin_data_rw_tx_for(collection)
        .expect("data transaction");
    Midge::record_projection_hash_maintenance_debt_in_tx(&mut tx, collection, generation)
        .expect("stage hash debt");
    tx.commit(midge.write_options_buffered())
        .expect("publish hash debt");
}

fn read_key(midge: &Midge, collection: &str, key: &[u8]) -> Option<Vec<u8>> {
    let tx = midge
        .begin_data_readonly_tx_for(collection)
        .expect("data read transaction");
    tx.get(key)
        .expect("read native key")
        .map(|value| value.to_vec())
}

fn update_row(midge: &Midge, collection: &str) -> Result<DocumentWriteBatchReport, CassieError> {
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    midge.apply_document_write_batch_with_options(
        collection,
        vec![DocumentWriteOp::Put {
            id: "row".to_owned(),
            payload: serde_json::json!({"value": 2}),
        }],
        &options,
    )
}

/// Refs #1630.
#[test]
fn should_preserve_previous_hashes_when_the_primary_transaction_rolls_back() {
    // Arrange
    let (midge, collection, _, generation) = fixture();
    let root = read_key(&midge, &collection, &Midge::root_hash_key(&collection)).unwrap();
    let epoch = midge.data_epoch().unwrap();
    set_document_write_storage_failures(DocumentWriteStorageFailure::Fenced, 1);

    // Act
    let result = update_row(&midge, &collection);

    // Assert
    assert!(matches!(
        result,
        Err(CassieError::Native(cntryl_midge::MidgeError::Fenced(_)))
    ));
    assert_eq!(midge.data_epoch().unwrap(), epoch);
    assert_eq!(
        midge.collection_generation(&collection).unwrap(),
        generation
    );
    assert_eq!(
        midge
            .get_document(&collection, "row")
            .unwrap()
            .unwrap()
            .payload,
        serde_json::json!({"value": 1})
    );
    assert_eq!(
        read_key(&midge, &collection, &Midge::root_hash_key(&collection)),
        Some(root)
    );
    assert!(midge.list_maintenance_debt().unwrap().is_empty());
}

/// Refs #1630.
#[test]
fn should_leave_only_rows_readable_between_hash_publications() {
    // Arrange
    let (midge, collection, _, generation) = fixture();
    let previous = midge.root_hash(&collection).unwrap().unwrap();

    // Act
    let report = update_row(&midge, &collection).unwrap();
    let debt = midge
        .maintenance_debt_for(&collection, PROJECTION_HASH_ARTIFACT)
        .unwrap()
        .unwrap();
    let stored = read_key(&midge, &collection, &Midge::root_hash_key(&collection));
    let row = midge.get_document(&collection, "row").unwrap().unwrap();
    let hashes = midge.list_row_hashes(&collection);
    let ranges = midge.list_range_hashes(&collection);
    let manifest = midge.projection_manifest_snapshot(&collection, true);
    midge.retry_maintenance_debt().unwrap();

    // Assert
    assert!(report.native_buffered_commit);
    assert_eq!(debt.target_generation, generation + 1);
    assert_eq!(
        midge.collection_generation(&collection).unwrap(),
        generation + 1
    );
    assert!(stored.is_none());
    assert_eq!(row.payload, serde_json::json!({"value": 2}));
    assert!(hashes.is_err());
    assert!(ranges.is_err());
    assert!(manifest.is_err());
    assert!(midge.list_maintenance_debt().unwrap().is_empty());
    let repaired = midge.root_hash(&collection).unwrap().unwrap();
    assert_eq!(repaired.built_generation, generation + 1);
    assert_ne!(repaired.digest, previous.digest);
}

/// Refs #1630.
#[test]
fn should_count_both_committed_rows_when_the_later_hash_refresh_runs_first() {
    use crate::catalog::ProjectionVerificationState;

    for initial in [511, 512] {
        // Arrange
        let (midge, collection, relation, _) = fixture();
        midge
            .put_documents(
                &collection,
                (1..initial)
                    .map(|id| (Some(format!("seed-{id}")), serde_json::json!({"value": 1})))
                    .collect(),
            )
            .unwrap();
        let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
        options.refresh_after_commit = false;
        let insert = |id: &str| {
            midge
                .apply_document_write_batch_with_options(
                    &collection,
                    vec![DocumentWriteOp::Put {
                        id: id.to_owned(),
                        payload: serde_json::json!({"value": 2}),
                    }],
                    &options,
                )
                .unwrap()
        };
        let earlier = insert("early");
        let later = insert("late");
        let debt = midge
            .maintenance_debt_for(&collection, PROJECTION_HASH_ARTIFACT)
            .unwrap()
            .unwrap();

        // Act
        // Both primary writes have committed. The first writer has yet to finish maintenance.
        midge
            .refresh_replayable_sql_maintenance_after_commit(
                &collection,
                later.row_delta,
                &later.changed_ids,
                relation,
            )
            .unwrap();
        let metadata = midge.projection_metadata(&collection).unwrap().unwrap();
        let root = midge.root_hash(&collection).unwrap();
        let count = midge.scan_documents(&collection).unwrap().len();

        // Assert
        assert_eq!([earlier.row_delta, later.row_delta], [1, 1]);
        assert_eq!(
            debt.target_generation,
            midge.collection_generation(&collection).unwrap()
        );
        assert_eq!(count, initial + 2);
        assert_eq!(
            metadata.hashes.root.row_count,
            u64::try_from(count).unwrap()
        );
        assert_eq!(
            metadata.hashes.root.state,
            ProjectionVerificationState::Stale,
            "{initial} previously covered rows, {count} committed rows"
        );
        assert!(root.is_none());
        assert!(!midge
            .has_projection_hash_maintenance_debt(&collection)
            .unwrap());
    }
}

/// Refs #1630.
#[test]
fn should_preserve_a_root_replaced_before_primary_debt_publication() {
    // Arrange
    let (midge, collection, _, generation) = fixture();
    let key = Midge::root_hash_key(&collection);
    let root = read_key(&midge, &collection, &key).unwrap();
    let options = midge.write_options_buffered();
    let mut primary = midge.begin_data_rw_tx_for(&collection).unwrap();
    Midge::record_row_write_debt_in_tx(&mut primary, &collection, generation + 1, (false, options))
        .unwrap();
    let mut replacement = midge.begin_data_rw_tx_for(&collection).unwrap();
    replacement.put(key.clone(), root.clone(), None).unwrap();
    replacement.commit(options).unwrap();

    // Act
    let result = primary.commit(options).map_err(CassieError::from);

    // Assert
    assert!(
        matches!(
            result,
            Err(CassieError::Native(
                cntryl_midge::MidgeError::WriteConflict(_)
            ))
        ),
        "{result:?}"
    );
    assert_eq!(read_key(&midge, &collection, &key), Some(root));
    assert!(midge.list_maintenance_debt().unwrap().is_empty());
}

/// Refs #1630.
#[test]
fn should_preserve_a_root_replaced_before_terminal_hash_publication() {
    // Arrange
    let (midge, collection, relation, generation) = fixture();
    let key = Midge::root_hash_key(&collection);
    let root = read_key(&midge, &collection, &key).unwrap();
    write_hash_debt(&midge, &collection, generation);
    let writer = Arc::clone(&midge);
    let table = collection.clone();
    let replacement = root.clone();
    BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| {
        slot.replace(Some(Box::new(move || {
            let key = Midge::root_hash_key(&table);
            assert!(read_key(&writer, &table, &key).is_none());
            let mut tx = writer.begin_data_rw_tx_for(&table).unwrap();
            tx.put(key, replacement, None).unwrap();
            tx.commit(writer.write_options_buffered()).unwrap();
        })));
    });

    // Act
    let result =
        midge.refresh_replayable_sql_maintenance_after_commit(&collection, 0, &[], relation);

    // Assert
    assert!(
        matches!(
            result,
            Err(CassieError::Native(
                cntryl_midge::MidgeError::WriteConflict(_)
            ))
        ),
        "{result:?}"
    );
    assert_eq!(read_key(&midge, &collection, &key), Some(root));
    assert!(midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
}

#[cfg(feature = "replay-benchmark-observation")]
/// Refs #1630.
#[test]
fn should_batch_hash_changes_above_the_publication_limit() {
    // Arrange
    let (midge, collection, relation, _) = fixture();
    let create_row = |id: String| DocumentWriteOp::Put {
        id,
        payload: serde_json::json!({"value": 1}),
    };
    midge
        .apply_document_write_batch(
            &collection,
            (1..500).map(|i| create_row(format!("old-{i}"))).collect(),
        )
        .unwrap();
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    let replace = |count: usize, prefix: &str| {
        let old = midge.list_row_hashes(&collection).unwrap();
        let mut writes = Vec::with_capacity(2 * count);
        for (i, row) in old.into_iter().take(count).enumerate() {
            writes.push(DocumentWriteOp::Delete { id: row.row_id });
            writes.push(create_row(format!("{prefix}-{i}")));
        }
        let report = midge
            .apply_document_write_batch_with_options(&collection, writes, &options)
            .unwrap();
        assert_eq!(report.row_delta, 0);
        let (result, native) = crate::adapter::observe_native_commits(|| {
            midge.refresh_replayable_sql_maintenance_after_commit(&collection, 0, &[], relation)
        });
        result.unwrap();
        native
    };

    // Act
    // Both ranges change. Each replaced row contributes one deletion and one new hash.
    let at_limit = replace(499, "next");
    let over_limit = replace(500, "final");

    // Assert
    assert_eq!(at_limit.succeeded, 1, "{at_limit:?}");
    assert_eq!(over_limit.succeeded, 5, "{over_limit:?}");
    let hashes = midge.list_row_hashes(&collection).unwrap();
    assert_eq!(hashes.len(), 500);
    assert!(hashes.iter().all(|row| row.row_id.starts_with("final-")));
    assert_eq!(
        midge.root_hash(&collection).unwrap().unwrap().row_count,
        500
    );
    assert!(!midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}

#[cfg(feature = "replay-benchmark-observation")]
/// Refs #1630.
#[test]
fn should_remove_an_existing_root_in_a_separate_fallback_commit() {
    // Arrange
    let (midge, collection, relation, generation) = fixture();
    write_hash_debt(&midge, &collection, generation);
    assert!(read_key(&midge, &collection, &Midge::root_hash_key(&collection)).is_some());

    // Act
    let (result, native) = crate::adapter::observe_native_commits(|| {
        midge.refresh_replayable_sql_maintenance_after_commit(&collection, 0, &[], relation)
    });

    // Assert
    result.unwrap();
    assert_eq!(native.hash_maintenance_attempts, 2, "{native:?}");
    assert_eq!(native.succeeded, 2, "{native:?}");
    assert!(midge.root_hash(&collection).unwrap().is_some());
    assert!(!midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}

#[test]
fn should_preserve_same_byte_debt_replaced_during_eager_hash_publication() {
    // Arrange
    let (midge, collection, relation, generation) = fixture();
    write_hash_debt(&midge, &collection, generation);
    let debt_key = Midge::maintenance_debt_key(&collection, PROJECTION_HASH_ARTIFACT);
    let debt = read_key(&midge, &collection, &debt_key).expect("durable debt");
    let metadata_key = Midge::projection_key(&collection);
    let metadata = read_key(&midge, &collection, &metadata_key);
    let writer = Arc::clone(&midge);
    let writer_collection = collection.clone();
    let writer_key = debt_key.clone();
    let replacement = debt.clone();
    BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| {
        slot.replace(Some(Box::new(move || {
            let mut tx = writer
                .begin_data_rw_tx_for(&writer_collection)
                .expect("replacement transaction");
            tx.put(writer_key, replacement, None)
                .expect("stage exact same debt bytes");
            tx.commit(writer.write_options_buffered())
                .expect("publish same-byte replacement");
        })));
    });

    // Act
    let result =
        midge.refresh_replayable_sql_maintenance_after_commit(&collection, 0, &[], relation);

    // Assert
    assert!(
        matches!(
            result,
            Err(crate::adapter::CassieError::Native(
                cntryl_midge::MidgeError::WriteConflict(_)
            ))
        ),
        "{result:?}"
    );
    assert_eq!(read_key(&midge, &collection, &debt_key), Some(debt));
    assert_eq!(read_key(&midge, &collection, &metadata_key), metadata);
    assert!(read_key(&midge, &collection, &Midge::root_hash_key(&collection)).is_none());
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
}

#[test]
fn should_preserve_debt_for_a_different_generation_during_eager_hash_publication() {
    // Arrange
    let (midge, collection, relation, generation) = fixture();
    write_hash_debt(&midge, &collection, generation + 1);
    let key = Midge::maintenance_debt_key(&collection, PROJECTION_HASH_ARTIFACT);
    let debt = read_key(&midge, &collection, &key).expect("durable debt");

    // Act
    midge
        .refresh_replayable_sql_maintenance_after_commit(&collection, 0, &[], relation)
        .expect("publish the current generation's hashes");

    // Assert
    assert_eq!(read_key(&midge, &collection, &key), Some(debt));
    assert!(read_key(&midge, &collection, &Midge::root_hash_key(&collection)).is_some());
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
}

#[test]
fn should_leave_malformed_debt_for_recovery_after_eager_hash_publication() {
    // Arrange
    let (midge, collection, relation, _) = fixture();
    let key = Midge::maintenance_debt_key(&collection, PROJECTION_HASH_ARTIFACT);
    let malformed = b"not a debt record".to_vec();
    let mut tx = midge
        .begin_data_rw_tx_for(&collection)
        .expect("data transaction");
    tx.put(key.clone(), malformed.clone(), None)
        .expect("stage malformed debt");
    tx.commit(midge.write_options_buffered())
        .expect("publish malformed debt");

    // Act
    midge
        .refresh_replayable_sql_maintenance_after_commit(&collection, 0, &[], relation)
        .expect("publish the hashes without retiring the malformed marker");

    // Assert
    assert_eq!(read_key(&midge, &collection, &key), Some(malformed));
    assert!(read_key(&midge, &collection, &Midge::root_hash_key(&collection)).is_some());
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
}
