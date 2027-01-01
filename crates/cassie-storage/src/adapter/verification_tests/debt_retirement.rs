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
    fixture_with_storage(Midge::new_in_memory("postgres").expect("memory fixture"))
}

fn fixture_with_storage(midge: Midge) -> (Arc<Midge>, String, u64, u64) {
    let midge = Arc::new(midge);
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

/// Leaves the root in place, as versions did that did not remove it with a
/// schema change.
fn write_hash_debt(midge: &Midge, collection: &str, generation: u64) {
    let mut tx = midge
        .begin_data_rw_tx_for(collection)
        .expect("data transaction");
    let (key, marker) = Midge::projection_hash_maintenance_debt_write(&tx, collection, generation)
        .expect("encode hash debt");
    tx.put(key, marker, None).expect("stage hash debt");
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
    assert_eq!(midge.list_maintenance_debt().unwrap(), []);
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
    assert_eq!(midge.list_maintenance_debt().unwrap(), []);
    let repaired = midge.root_hash(&collection).unwrap().unwrap();
    assert_eq!(repaired.built_generation, generation + 1);
    assert_ne!(repaired.digest, previous.digest);
}

fn covered_table(initial: usize) -> (Arc<Midge>, String, u64) {
    seed_covered_table(fixture(), initial)
}

fn seed_covered_table(
    (midge, collection, relation, _): (Arc<Midge>, String, u64, u64),
    initial: usize,
) -> (Arc<Midge>, String, u64) {
    midge
        .put_documents(
            &collection,
            (1..initial)
                .map(|id| (Some(format!("seed-{id}")), serde_json::json!({"value": 1})))
                .collect(),
        )
        .unwrap();
    (midge, collection, relation)
}

fn insert_pending(midge: &Midge, collection: &str, id: &str) -> DocumentWriteBatchReport {
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    midge
        .apply_document_write_batch_with_options(
            collection,
            vec![DocumentWriteOp::Put {
                id: id.to_owned(),
                payload: serde_json::json!({"value": 2}),
            }],
            &options,
        )
        .unwrap()
}

/// Refs #1630.
#[test]
fn should_count_a_deferred_insert_when_a_direct_write_finishes_first() {
    // Arrange
    let (midge, collection, relation) = covered_table(512);
    let deferred = insert_pending(&midge, &collection, "early");

    // Act
    midge
        .put_document(
            &collection,
            Some("direct".into()),
            serde_json::json!({"value": 3}),
        )
        .unwrap();
    let hashes = midge
        .projection_metadata(&collection)
        .unwrap()
        .unwrap()
        .hashes;
    let metadata = read_key(&midge, &collection, &Midge::projection_key(&collection));
    midge
        .refresh_replayable_sql_maintenance_after_commit(
            &collection,
            deferred.row_delta,
            &deferred.changed_ids,
            relation,
        )
        .unwrap();

    // Assert
    assert_eq!(midge.scan_documents(&collection).unwrap().len(), 514);
    assert_eq!(hashes.rows.row_count, 514);
    assert_eq!(hashes.root.row_count, 514);
    assert_eq!(
        hashes.root.state,
        crate::catalog::ProjectionVerificationState::Stale
    );
    assert_eq!(
        read_key(&midge, &collection, &Midge::projection_key(&collection)),
        metadata
    );
    assert!(midge.root_hash(&collection).unwrap().is_none());
    assert!(!midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}

fn pending_copy(midge: &Midge, collection: &str) -> DocumentWriteBatchReport {
    use crate::adapter::{request_test_support::TestRequest, DocumentWriteRef};
    use std::collections::BTreeMap;

    let payload = serde_json::json!({"value": 3});
    let writes = BTreeMap::from([(
        collection.to_owned(),
        vec![DocumentWriteRef::Put {
            id: "copy",
            payload: crate::adapter::DocumentPayload::Value(&payload),
        }],
    )]);
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    let request = TestRequest::default();
    let mut reports = midge
        .apply_borrowed_copy_write_batches(&writes, &options, &request.context())
        .unwrap();
    reports.remove(collection).unwrap()
}

/// Refs #1630.
#[test]
fn should_skip_late_copy_hash_maintenance_after_a_newer_publication() {
    // Arrange
    let (midge, collection, relation) = covered_table(512);
    let copy = pending_copy(&midge, &collection);
    let later = insert_pending(&midge, &collection, "later");
    midge
        .refresh_replayable_sql_maintenance_after_commit(
            &collection,
            later.row_delta,
            &later.changed_ids,
            relation,
        )
        .unwrap();
    let key = Midge::projection_key(&collection);
    let published = read_key(&midge, &collection, &key);

    // Act
    midge
        .refresh_document_maintenance_after_commit(&collection, copy.row_delta, &copy.changed_ids)
        .unwrap();

    // Assert
    assert!(copy.native_buffered_commit);
    assert_eq!(midge.scan_documents(&collection).unwrap().len(), 514);
    let metadata = midge.projection_metadata(&collection).unwrap().unwrap();
    assert_eq!(metadata.hashes.root.row_count, 514);
    assert_eq!(read_key(&midge, &collection, &key), published);
    assert!(!midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}

/// Refs #1630.
#[test]
fn should_include_deferred_rows_in_copy_hash_maintenance() {
    // Arrange
    let (midge, collection, _) = covered_table(512);
    insert_pending(&midge, &collection, "early");
    let report = pending_copy(&midge, &collection);

    // Act
    midge
        .refresh_document_maintenance_after_commit(
            &collection,
            report.row_delta,
            &report.changed_ids,
        )
        .unwrap();

    // Assert
    assert!(report.native_buffered_commit);
    let hashes = midge
        .projection_metadata(&collection)
        .unwrap()
        .unwrap()
        .hashes;
    assert_eq!(hashes.root.row_count, 514);
    assert_eq!(
        hashes.root.state,
        crate::catalog::ProjectionVerificationState::Stale
    );
    assert!(!midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}

/// Refs #1630.
#[test]
fn should_preserve_opaque_hash_debt_during_direct_maintenance() {
    // Arrange
    let (midge, collection, _, _) = fixture();
    let key = Midge::maintenance_debt_key(&collection, PROJECTION_HASH_ARTIFACT);
    let opaque = b"unreadable hash debt".to_vec();
    let mut tx = midge.begin_data_rw_tx_for(&collection).unwrap();
    tx.put(key.clone(), opaque.clone(), None).unwrap();
    tx.commit(midge.write_options_buffered()).unwrap();

    // Act
    midge
        .put_document(
            &collection,
            Some("direct".into()),
            serde_json::json!({"value": 3}),
        )
        .unwrap();

    // Assert
    assert_eq!(midge.scan_documents(&collection).unwrap().len(), 2);
    assert_eq!(read_key(&midge, &collection, &key), Some(opaque));
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
    assert!(midge.root_hash(&collection).unwrap().is_none());
}

/// Refs #1630.
#[test]
fn should_recount_visible_rows_when_a_legacy_marker_has_no_delta() {
    // Arrange
    let (midge, collection, relation) = covered_table(511);
    insert_pending(&midge, &collection, "early");
    let generation = midge.collection_generation(&collection).unwrap();
    write_hash_debt(&midge, &collection, generation);
    let key = Midge::maintenance_debt_key(&collection, PROJECTION_HASH_ARTIFACT);
    let legacy = read_key(&midge, &collection, &key).unwrap();
    let legacy: serde_json::Value = serde_json::from_slice(&legacy).unwrap();
    assert!(legacy.get("pending_row_delta").is_none());
    let later = insert_pending(&midge, &collection, "late");

    // Act
    midge
        .refresh_replayable_sql_maintenance_after_commit(
            &collection,
            later.row_delta,
            &later.changed_ids,
            relation,
        )
        .unwrap();

    // Assert
    let hashes = midge
        .projection_metadata(&collection)
        .unwrap()
        .unwrap()
        .hashes;
    assert_eq!(hashes.root.row_count, 513);
    assert_eq!(
        hashes.root.state,
        crate::catalog::ProjectionVerificationState::Stale
    );
    assert!(read_key(&midge, &collection, &Midge::root_hash_key(&collection)).is_none());
    assert!(read_key(&midge, &collection, &key).is_none());
}

/// Refs #1630.
#[test]
fn should_count_legacy_rows_once_when_modern_keys_shadow_documents() {
    // Arrange
    let (midge, collection, relation) = covered_table(512);
    let report = insert_pending(&midge, &collection, "late");
    let generation = midge.collection_generation(&collection).unwrap();
    write_hash_debt(&midge, &collection, generation);
    let modern = Midge::row_key(relation, "seed-1");
    let legacy = read_key(&midge, &collection, &modern).unwrap();
    let mut tx = midge.begin_data_rw_tx_for(&collection).unwrap();
    tx.put(Midge::doc_key(&collection, "seed-1"), legacy, None)
        .unwrap();
    tx.delete(modern).unwrap();
    tx.put(Midge::doc_key(&collection, "seed-2"), vec![u8::MAX], None)
        .unwrap();
    tx.commit(midge.write_options_buffered()).unwrap();

    // Act
    midge
        .refresh_replayable_sql_maintenance_after_commit(
            &collection,
            report.row_delta,
            &report.changed_ids,
            relation,
        )
        .unwrap();

    // Assert
    let hashes = midge
        .projection_metadata(&collection)
        .unwrap()
        .unwrap()
        .hashes;
    assert_eq!(midge.scan_documents(&collection).unwrap().len(), 513);
    assert_eq!(hashes.root.row_count, 513);
    assert_eq!(
        hashes.root.state,
        crate::catalog::ProjectionVerificationState::Stale
    );
    assert!(midge.root_hash(&collection).unwrap().is_none());
    assert!(!midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}

/// Refs #1630.
#[test]
fn should_retire_overlapping_stale_debt_after_a_zero_delta_update() {
    // Arrange
    let (midge, collection, relation) = covered_table(512);
    let earlier = update_row(&midge, &collection).unwrap();
    let later = insert_pending(&midge, &collection, "late");
    let key = Midge::maintenance_debt_key(&collection, PROJECTION_HASH_ARTIFACT);
    let marker: serde_json::Value =
        serde_json::from_slice(&read_key(&midge, &collection, &key).unwrap()).unwrap();

    // Act
    let finish = || {
        midge.refresh_replayable_sql_maintenance_after_commit(
            &collection,
            later.row_delta,
            &later.changed_ids,
            relation,
        )
    };
    #[cfg(feature = "replay-benchmark-observation")]
    let (result, native) = crate::adapter::observe_native_commits(finish);
    #[cfg(not(feature = "replay-benchmark-observation"))]
    let result = finish();

    // Assert
    result.unwrap();
    assert_eq!(earlier.row_delta, 0);
    assert_eq!(marker["pending_row_delta"], 1);
    assert_eq!(marker["overlapping"], true);
    #[cfg(feature = "replay-benchmark-observation")]
    assert_eq!(native.hash_maintenance_attempts, 1, "{native:?}");
    assert!(read_key(&midge, &collection, &key).is_none());
    let hashes = midge
        .projection_metadata(&collection)
        .unwrap()
        .unwrap()
        .hashes;
    assert_eq!(hashes.root.row_count, 513);
    assert_eq!(
        hashes.root.state,
        crate::catalog::ProjectionVerificationState::Stale
    );
}

/// Refs #1630.
#[test]
fn should_preserve_same_byte_debt_replaced_during_stale_hash_publication() {
    // Arrange
    let path =
        std::env::temp_dir().join(format!("cassie-stale-ownership-{}", uuid::Uuid::new_v4()));
    let midge =
        Midge::new_local_short_lease_for_test(&path, "postgres", std::time::Duration::from_secs(2))
            .unwrap();
    let (midge, collection, relation) = seed_covered_table(fixture_with_storage(midge), 512);
    let report = insert_pending(&midge, &collection, "late");
    let key = Midge::maintenance_debt_key(&collection, PROJECTION_HASH_ARTIFACT);
    let debt = read_key(&midge, &collection, &key).unwrap();
    let marker: serde_json::Value = serde_json::from_slice(&debt).unwrap();
    assert_eq!(marker["pending_row_delta"], 1);
    assert!(marker.get("overlapping").is_none());
    assert_eq!(
        midge
            .projection_metadata(&collection)
            .unwrap()
            .unwrap()
            .hashes
            .rows
            .row_count,
        512
    );
    let metadata_key = Midge::projection_key(&collection);
    let metadata = read_key(&midge, &collection, &metadata_key);
    let writer = Arc::clone(&midge);
    let table = collection.clone();
    let replacement = debt.clone();
    BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| {
        slot.replace(Some(Box::new(move || {
            let mut tx = writer.begin_data_rw_tx_for(&table).unwrap();
            let key = Midge::maintenance_debt_key(&table, PROJECTION_HASH_ARTIFACT);
            tx.put(key, replacement, None).unwrap();
            tx.commit(writer.write_options_buffered()).unwrap();
        })));
    });

    // Act
    let result = midge.refresh_replayable_sql_maintenance_after_commit(
        &collection,
        report.row_delta,
        &report.changed_ids,
        relation,
    );
    BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| slot.borrow_mut().take());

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
    assert_eq!(read_key(&midge, &collection, &key), Some(debt));
    assert_eq!(read_key(&midge, &collection, &metadata_key), metadata);
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
    assert!(read_key(&midge, &collection, &Midge::root_hash_key(&collection)).is_none());
    drop(midge);
    std::fs::remove_dir_all(path).unwrap();
}

/// The later writer owns the debt. Its published metadata and root must
/// survive the earlier writer's delayed maintenance.
fn finish_later_write_first(
    initial: usize,
    writes: [DocumentWriteOp; 2],
) -> (
    crate::catalog::ProjectionHashMeta,
    Option<crate::adapter::RootHashRecord>,
) {
    let (midge, collection, relation) = covered_table(initial);
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    let commit = |write| {
        let report = midge
            .apply_document_write_batch_with_options(&collection, vec![write], &options)
            .unwrap();
        assert!(report.native_buffered_commit);
        let debt = midge
            .maintenance_debt_for(&collection, PROJECTION_HASH_ARTIFACT)
            .unwrap()
            .unwrap();
        assert_eq!(
            debt.target_generation,
            midge.collection_generation(&collection).unwrap()
        );
        (report, debt.target_generation)
    };
    let [first, second] = writes;
    let (earlier, earlier_generation) = commit(first);
    let (later, later_generation) = commit(second);
    assert_eq!(later_generation, earlier_generation + 1);

    let refresh = |report: &DocumentWriteBatchReport| {
        midge
            .refresh_replayable_sql_maintenance_after_commit(
                &collection,
                report.row_delta,
                &report.changed_ids,
                relation,
            )
            .unwrap();
    };
    let publication = || {
        (
            read_key(&midge, &collection, &Midge::projection_key(&collection)),
            read_key(&midge, &collection, &Midge::root_hash_key(&collection)),
            midge
                .has_projection_hash_maintenance_debt(&collection)
                .unwrap(),
        )
    };
    refresh(&later);
    let published = publication();
    let metadata = midge.projection_metadata(&collection).unwrap().unwrap();
    let root = midge.root_hash(&collection).unwrap();
    refresh(&earlier);
    let after_earlier = publication();

    let actual = i64::try_from(midge.scan_documents(&collection).unwrap().len()).unwrap();
    assert_eq!(
        actual,
        i64::try_from(initial).unwrap() + earlier.row_delta + later.row_delta
    );
    assert_eq!(
        midge.collection_generation(&collection).unwrap(),
        later_generation
    );
    assert!(!published.2, "the later pass must retire its debt");
    assert_eq!(
        after_earlier, published,
        "the earlier pass changed the later publication"
    );
    let count = u64::try_from(actual).unwrap();
    assert_eq!(metadata.hashes.rows.row_count, count);
    assert_eq!(metadata.hashes.ranges.row_count, count);
    assert_eq!(metadata.hashes.root.row_count, count);
    if let Some(root) = &root {
        assert_eq!(root.built_generation, later_generation);
        assert_eq!(root.row_count, count);
    }
    (metadata.hashes, root)
}

fn overlapping_inserts() -> [DocumentWriteOp; 2] {
    ["early", "late"].map(|id| DocumentWriteOp::Put {
        id: id.to_owned(),
        payload: serde_json::json!({"value": 2}),
    })
}

/// Refs #1630.
#[test]
fn should_count_both_committed_rows_when_the_later_hash_refresh_runs_first() {
    // Arrange
    let writes = overlapping_inserts();

    // Act
    let (hashes, root) = finish_later_write_first(511, writes);

    // Assert
    assert_eq!(hashes.root.row_count, 513);
    assert_eq!(
        hashes.root.state,
        crate::catalog::ProjectionVerificationState::Stale
    );
    assert!(root.is_none());
}

/// Refs #1630.
#[test]
fn should_report_514_rows_after_two_writes_overtake_512_row_coverage() {
    // Arrange
    let writes = overlapping_inserts();

    // Act
    let (hashes, root) = finish_later_write_first(512, writes);

    // Assert
    assert_eq!(hashes.root.row_count, 514);
    assert_eq!(
        hashes.root.state,
        crate::catalog::ProjectionVerificationState::Stale
    );
    assert!(root.is_none());
}

/// Refs #1630.
#[test]
fn should_publish_current_hashes_when_two_deletes_return_to_the_row_limit() {
    // Arrange
    let writes = ["seed-1", "seed-2"].map(|id| DocumentWriteOp::Delete { id: id.to_owned() });

    // Act
    let (hashes, root) = finish_later_write_first(514, writes);

    // Assert
    assert_eq!(hashes.root.row_count, 512);
    assert_eq!(
        hashes.root.state,
        crate::catalog::ProjectionVerificationState::Current
    );
    assert_eq!(root.unwrap().row_count, 512);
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
    Midge::record_row_write_debt_in_tx(
        &mut primary,
        &collection,
        generation + 1,
        Some(0),
        None,
        (false, options),
    )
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
    assert_eq!(midge.list_maintenance_debt().unwrap(), []);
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
    for (obsolete, expected_commits) in [(998, 1), (999, 5)] {
        // Arrange
        let (midge, collection, relation, _) = fixture();
        let old_range = midge.list_range_hashes(&collection).unwrap().remove(0);
        let report = update_row(&midge, &collection).unwrap();
        let expected = midge
            .compute_expected_row_hash(&collection, "row", &serde_json::json!({"value": 2}))
            .unwrap();
        let (live_key, _) = expected.stored_entry().unwrap();
        assert!(read_key(&midge, &collection, &live_key).is_some());

        // The primary write already maintained the live hash. Simulate a damaged
        // hash set with that hash missing, obsolete hashes and one stale range.
        let mut tx = midge.begin_data_rw_tx_for(&collection).unwrap();
        tx.delete(live_key).unwrap();
        for id in 0..obsolete {
            let record = midge
                .compute_expected_row_hash(
                    &collection,
                    &format!("obsolete-{id}"),
                    &serde_json::json!({"value": 1}),
                )
                .unwrap();
            let (key, value) = record.stored_entry().unwrap();
            tx.put(key, value, None).unwrap();
        }
        tx.commit(midge.write_options_buffered()).unwrap();
        let stored = midge
            .raw_scan_prefix_for_collection(&collection, &Midge::row_hash_prefix(&collection))
            .unwrap();
        assert_eq!(stored.len(), obsolete);
        assert!(read_key(&midge, &collection, &Midge::root_hash_key(&collection)).is_none());

        // Act
        let (result, native) = crate::adapter::observe_native_commits(|| {
            midge.refresh_replayable_sql_maintenance_after_commit(
                &collection,
                report.row_delta,
                &report.changed_ids,
                relation,
            )
        });

        // Assert
        result.unwrap();
        assert_eq!(
            native.succeeded,
            expected_commits,
            "{} pending changes: {native:?}",
            obsolete + 2
        );
        let hashes = midge.list_row_hashes(&collection).unwrap();
        assert_eq!(hashes.len(), 1);
        assert_eq!(hashes[0].row_id, "row");
        assert_eq!(hashes[0].digest, expected.digest);
        let ranges = midge.list_range_hashes(&collection).unwrap();
        assert_eq!(ranges.len(), 1);
        assert_ne!(ranges[0].digest, old_range.digest);
        assert_eq!(midge.root_hash(&collection).unwrap().unwrap().row_count, 1);
        assert!(!midge
            .has_projection_hash_maintenance_debt(&collection)
            .unwrap());
    }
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
