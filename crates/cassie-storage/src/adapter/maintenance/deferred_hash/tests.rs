use std::sync::mpsc;
use std::time::Duration;

use cassie_core::types::DataType;

use crate::adapter::{DocumentWriteBatchOptions, DocumentWriteOp, FieldSchema, Schema};

use super::{Midge, PROJECTION_HASH_ARTIFACT};

fn collection_with_current_hash(midge: &Midge, name: &str) -> String {
    let collection = midge.canonical_collection_name(name);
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
        .unwrap();
    midge
        .put_document(
            &collection,
            Some("row".to_owned()),
            serde_json::json!({"value": 1}),
        )
        .unwrap();
    collection
}

fn write_deferred_row(midge: &Midge, collection: &str, id: &str, value: i64) {
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    let report = midge
        .apply_document_write_batch_with_options(
            collection,
            vec![DocumentWriteOp::Put {
                id: id.to_owned(),
                payload: serde_json::json!({"value": value}),
            }],
            &options,
        )
        .unwrap();
    assert!(report.native_buffered_commit);
}

/// Refs #1630.
#[test]
fn should_finish_current_overlapping_hash_debt() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let collection = collection_with_current_hash(&midge, "deferred_hashes");
    let previous = midge.root_hash(&collection).unwrap().unwrap();
    write_deferred_row(&midge, &collection, "row", 2);
    write_deferred_row(&midge, &collection, "new", 3);

    // Act
    let pending = midge
        .maintenance_debt_for(&collection, PROJECTION_HASH_ARTIFACT)
        .unwrap();
    let root_before_repair = midge.root_hash(&collection).unwrap();
    let mut metadata = None;
    let finished = midge
        .try_finish_deferred_projection_hashes(&collection, |current| metadata = Some(current))
        .unwrap();

    // Assert
    assert_eq!(
        pending.unwrap().target_generation,
        previous.built_generation + 2
    );
    assert!(root_before_repair.is_none());
    assert!(finished);
    assert_eq!(midge.list_maintenance_debt().unwrap(), []);
    let root = midge.root_hash(&collection).unwrap().unwrap();
    assert_eq!(root.built_generation, previous.built_generation + 2);
    assert_ne!(root.digest, previous.digest);
    let metadata = metadata.unwrap();
    assert_eq!(
        metadata.hashes.root.digest.as_deref(),
        Some(root.digest.as_str())
    );
    assert_eq!(metadata.hashes.rows.row_count, 2);
}

/// Refs #1630.
#[test]
fn should_require_a_trusted_delta_to_stage_hash_only_post_commit_work() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let collection = collection_with_current_hash(&midge, "hash_only_admission");
    let current = midge.collection_generation(&collection).unwrap();
    let policy = midge.write_options_buffered();
    let mut plain = midge.begin_data_rw_tx_for(&collection).unwrap();
    let mut old = midge.begin_data_rw_tx_for(&collection).unwrap();
    Midge::record_projection_hash_maintenance_debt_in_tx(&mut old, &collection, current).unwrap();
    old.commit(policy).unwrap();
    let mut legacy = midge.begin_data_rw_tx_for(&collection).unwrap();

    // Act
    let plain_hash_only = Midge::record_row_write_debt_in_tx(
        &mut plain,
        &collection,
        current + 1,
        Some(1),
        None,
        (false, policy),
    )
    .unwrap();
    let legacy_hash_only = Midge::record_row_write_debt_in_tx(
        &mut legacy,
        &collection,
        current + 1,
        Some(1),
        None,
        (false, policy),
    )
    .unwrap();

    // Assert
    assert!(plain_hash_only);
    assert!(!legacy_hash_only);
}

/// Refs #1630.
#[test]
fn should_page_hash_debt_past_other_artifacts_and_a_retired_cursor() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let collection = collection_with_current_hash(&midge, "\"acquiring.hash.debt\"");
    write_deferred_row(&midge, &collection, "row", 2);
    let first_collection = midge.canonical_collection_name("a_other_artifact");
    let mut tx = midge.begin_data_rw_tx_for(&first_collection).unwrap();
    Midge::record_rollup_maintenance_debt_in_tx(&mut tx, &first_collection, 0).unwrap();
    tx.commit(midge.write_options_buffered()).unwrap();

    // Act
    let (filtered, cursor) = midge
        .scan_projection_hash_debt_page("postgres", None, 1)
        .unwrap();
    midge
        .clear_rollup_maintenance_debt(&first_collection, 0)
        .unwrap();
    let (hashes, end) = midge
        .scan_projection_hash_debt_page("postgres", cursor.as_deref(), 1)
        .unwrap();

    // Assert
    assert_eq!(filtered, Vec::<String>::new());
    assert!(cursor.is_some());
    assert_eq!(hashes, [collection]);
    assert!(end.is_none());
}

/// Refs #1630.
#[test]
fn should_find_and_repair_hash_debt_in_a_quoted_database() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let database = "TenantCase";
    midge.create_database(database, None).unwrap();
    let collection = collection_with_current_hash(&midge, "\"TenantCase\".public.repair_check");
    write_deferred_row(&midge, &collection, "row", 7);
    let generation = midge.collection_generation(&collection).unwrap();

    // Act
    let (collections, continuation) = midge
        .scan_projection_hash_debt_page(database, None, 1)
        .unwrap();
    let mut metadata = None;
    let finished = midge
        .try_finish_deferred_projection_hashes(&collections[0], |current| metadata = Some(current))
        .unwrap();
    let root = midge.root_hash(&collection).unwrap();

    // Assert
    assert_eq!(collections, [collection]);
    assert!(continuation.is_none());
    assert!(finished);
    let root = root.unwrap();
    assert_eq!(root.built_generation, generation);
    assert_eq!(metadata.unwrap().hashes.root.digest, Some(root.digest));
}

/// Refs #1630.
#[test]
fn should_retire_owned_hash_debt_when_a_rename_rebuilds_coverage() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let source = collection_with_current_hash(&midge, "hash_rename_source");
    let target = midge.canonical_collection_name("hash_rename_target");
    write_deferred_row(&midge, &source, "row", 7);
    let generation = midge.collection_generation(&source).unwrap();
    let mut tx = midge.begin_data_rw_tx_for(&source).unwrap();
    Midge::record_rollup_maintenance_debt_in_tx(&mut tx, &source, generation).unwrap();
    tx.commit(midge.write_options_buffered()).unwrap();
    assert!(midge.root_hash(&source).unwrap().is_none());

    // Act
    midge.rename_collection(&source, &target).unwrap();
    let debt = midge.list_maintenance_debt().unwrap();
    let root = midge.root_hash(&target).unwrap();

    // Assert
    assert_eq!(debt.len(), 1);
    assert_eq!(debt[0].collection, target);
    assert_eq!(debt[0].artifact, super::ROLLUP_ARTIFACT);
    assert_eq!(debt[0].target_generation, generation);
    assert_eq!(root.unwrap().built_generation, generation);
}

/// Refs #1630.
#[test]
fn should_leave_hash_debt_pending_when_a_writer_owns_the_collection_gate() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let collection = collection_with_current_hash(&midge, "busy_hash_debt");
    write_deferred_row(&midge, &collection, "row", 2);
    let gate = midge.collection_write_gate(&collection);
    let guard = gate.lock();
    let (outcome, observed) = mpsc::channel();

    // Act
    let before_release = std::thread::scope(|scope| {
        scope.spawn(|| {
            let result = midge.try_finish_deferred_projection_hashes(&collection, |_| {});
            outcome.send(result).unwrap();
        });
        let result = observed.recv_timeout(Duration::from_secs(5));
        drop(guard);
        result
    });

    // Assert
    assert!(!before_release
        .expect("repair must return with the gate held")
        .unwrap());
    assert!(midge
        .maintenance_debt_for(&collection, PROJECTION_HASH_ARTIFACT)
        .unwrap()
        .is_some());
    assert!(midge
        .try_finish_deferred_projection_hashes(&collection, |_| {})
        .unwrap());
}

/// Refs #1630.
#[test]
fn should_preserve_a_replaced_or_legacy_marker_for_recovery() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let collection = collection_with_current_hash(&midge, "replaced_hash_debt");
    write_deferred_row(&midge, &collection, "row", 2);
    let current = midge.collection_generation(&collection).unwrap();

    for marker_generation in [current - 1, current] {
        let mut tx = midge.begin_data_rw_tx_for(&collection).unwrap();
        Midge::record_projection_hash_maintenance_debt_in_tx(
            &mut tx,
            &collection,
            marker_generation,
        )
        .unwrap();
        tx.commit(midge.write_options_buffered()).unwrap();
        let previous = midge
            .maintenance_debt_for(&collection, PROJECTION_HASH_ARTIFACT)
            .unwrap();

        // Act
        let mut published = false;
        let finished = midge
            .try_finish_deferred_projection_hashes(&collection, |_| published = true)
            .unwrap();

        // Assert
        assert!(finished);
        assert!(!published);
        assert_eq!(
            midge
                .maintenance_debt_for(&collection, PROJECTION_HASH_ARTIFACT)
                .unwrap(),
            previous
        );
        assert!(midge.root_hash(&collection).unwrap().is_none());
    }
}

/// Refs #1630.
#[test]
fn should_keep_hash_debt_when_the_trusted_count_disagrees_with_live_rows() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let collection = collection_with_current_hash(&midge, "hash_count_mismatch");
    let mut metadata = midge.projection_metadata(&collection).unwrap().unwrap();
    metadata.hashes.rows.row_count = 0;
    midge.put_projection_metadata(&metadata).unwrap();
    write_deferred_row(&midge, &collection, "row", 2);
    let pending = midge
        .maintenance_debt_for(&collection, PROJECTION_HASH_ARTIFACT)
        .unwrap();

    // Act
    let mut published = false;
    let finished = midge
        .try_finish_deferred_projection_hashes(&collection, |_| published = true)
        .unwrap();

    // Assert
    assert!(finished);
    assert!(!published);
    assert_eq!(
        midge
            .maintenance_debt_for(&collection, PROJECTION_HASH_ARTIFACT)
            .unwrap(),
        pending
    );
    assert!(midge.root_hash(&collection).unwrap().is_none());
}
