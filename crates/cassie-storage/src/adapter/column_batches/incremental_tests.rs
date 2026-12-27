use std::collections::BTreeMap;

use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use super::{
    CassieError, ColumnBatchMetadata, ColumnBatchScanDecision, ColumnBatchScanFallbackReason,
    IndexKind, IndexMeta, Midge,
};
use crate::adapter::documents::{
    DocumentWriteBatchOptions, DocumentWriteBatchReport, DocumentWriteOp,
};

const COLLECTION: &str = "public.incremental_column_rows";
const INDEX: &str = "incremental_body";
const SECOND_INDEX: &str = "incremental_body_second";

fn seed(midge: &Midge, rows: usize) -> IndexMeta {
    midge
        .create_collection(
            COLLECTION,
            Schema {
                fields: vec![FieldSchema {
                    name: "body".to_owned(),
                    data_type: DataType::Text,
                    nullable: false,
                }],
            },
        )
        .unwrap();
    midge
        .put_documents(
            COLLECTION,
            (0..rows)
                .map(|row| (Some(format!("row-{row:03}")), json!({ "body": "old" })))
                .collect(),
        )
        .unwrap();
    create_index(midge, INDEX)
}

fn create_index(midge: &Midge, name: &str) -> IndexMeta {
    let index = IndexMeta {
        definition_semantics_version: 1,
        collection: midge.canonical_collection_name(COLLECTION),
        name: name.to_owned(),
        field: "body".to_owned(),
        fields: vec!["body".to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Column,
        unique: false,
        options: BTreeMap::from([("segment_size".to_owned(), "2".to_owned())]),
    };
    midge.put_index(&index).unwrap();
    midge.get_index(COLLECTION, name).unwrap().unwrap()
}

fn manifest(midge: &Midge) -> ColumnBatchMetadata {
    index_manifest(midge, INDEX)
}

fn index_manifest(midge: &Midge, index: &str) -> ColumnBatchMetadata {
    midge
        .get_column_batch_metadata(COLLECTION, index)
        .unwrap()
        .unwrap()
}

fn metric(midge: &Midge, field: &str) -> u64 {
    midge.column_batch_operational_metrics()[field]
        .as_u64()
        .unwrap()
}

fn defer_write(midge: &Midge, id: &str, body: &str) -> DocumentWriteBatchReport {
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    midge
        .apply_document_write_batch_with_options(
            COLLECTION,
            vec![DocumentWriteOp::Put {
                id: id.to_owned(),
                payload: json!({ "body": body }),
            }],
            &options,
        )
        .unwrap()
}

fn finish_write(midge: &Midge, report: &DocumentWriteBatchReport) {
    midge
        .refresh_document_maintenance_after_commit(
            COLLECTION,
            report.row_delta,
            &report.changed_ids,
        )
        .unwrap();
}

fn bodies(midge: &Midge) -> Vec<String> {
    let ColumnBatchScanDecision::Hit(result) = midge
        .scan_column_batch_projected_rows(COLLECTION, 2, &["body".to_owned()], None, None, None)
        .unwrap()
    else {
        panic!("column index must be current");
    };
    result
        .batches
        .iter()
        .flatten()
        .map(|row| row.payload["body"].as_str().unwrap().to_owned())
        .collect()
}

/// Refs #2050.
#[test]
fn should_replace_only_manifest_owned_revisions_with_an_old_snapshot_pinned() {
    let mut previous_io = None;
    for segment_count in [10, 100] {
        // Arrange
        let midge = Midge::new_in_memory("postgres").unwrap();
        let index = seed(&midge, segment_count * 2);
        let before = manifest(&midge);
        assert_eq!(before.segments.len(), segment_count);
        let (relation, storage) = Midge::column_batch_storage_ids(&index).unwrap();
        let touched = &before.segments[0];
        let old_rows = Midge::column_batch_row_ids_key(
            relation,
            storage,
            touched.segment_id,
            touched.revision,
        );
        let old_field = Midge::column_batch_field_key(
            relation,
            storage,
            touched.segment_id,
            touched.revision,
            "body",
        );
        let orphan = Midge::column_batch_row_ids_key(
            relation,
            storage,
            touched.segment_id,
            touched.revision + 99,
        );
        let mut injection = midge.begin_data_rw_tx_for(&index.collection).unwrap();
        injection
            .put(orphan.clone(), b"old orphan".to_vec(), None)
            .unwrap();
        injection.commit(midge.write_options_buffered()).unwrap();
        let pinned = midge.begin_data_readonly_tx_for(&index.collection).unwrap();
        let old_bytes = pinned.get(&old_field).unwrap().unwrap();
        let source_rows = metric(&midge, "maintenance_source_rows");
        let metrics_before = midge.column_batch_operational_metrics();

        // Act
        midge
            .put_document(
                COLLECTION,
                Some("row-000".to_owned()),
                json!({ "body": "new" }),
            )
            .unwrap();
        let after = manifest(&midge);
        let latest = midge.begin_data_readonly_tx_for(&index.collection).unwrap();

        // Assert
        assert_eq!(after.segments[0].revision, touched.revision + 1);
        assert_eq!(&after.segments[1..], &before.segments[1..]);
        assert_eq!(metric(&midge, "maintenance_source_rows") - source_rows, 2);
        assert!(latest.get(&old_rows).unwrap().is_none());
        assert!(latest.get(&old_field).unwrap().is_none());
        assert_eq!(
            latest.get(&orphan).unwrap().as_deref(),
            Some(b"old orphan".as_slice())
        );
        assert!(pinned.get(&old_rows).unwrap().is_some());
        assert_eq!(pinned.get(&old_field).unwrap(), Some(old_bytes));
        let metrics_after = midge.column_batch_operational_metrics();
        let delta = |key: &str| {
            metrics_after[key].as_u64().unwrap() - metrics_before[key].as_u64().unwrap_or(0)
        };
        let chunks = delta("maintenance_chunk_reads");
        let chunk_bytes = delta("maintenance_chunk_read_bytes");
        let manifest_bytes = delta("maintenance_manifest_read_bytes");
        assert_eq!(chunks, 2);
        assert!(chunk_bytes > 0);
        assert!(manifest_bytes > 0);
        if let Some((previous_chunks, previous_chunk_bytes, previous_manifest_bytes)) = previous_io
        {
            assert_eq!(chunks, previous_chunks);
            assert_eq!(chunk_bytes, previous_chunk_bytes);
            assert!(manifest_bytes > previous_manifest_bytes);
        }
        previous_io = Some((chunks, chunk_bytes, manifest_bytes));
        assert_eq!(bodies(&midge)[0], "new");
    }
}

/// Refs #2050.
#[test]
fn should_finish_two_committed_column_updates_without_rebuilding() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    seed(&midge, 4);
    let before = manifest(&midge);
    let rebuilds = metric(&midge, "full_rebuilds");
    let first = defer_write(&midge, "row-000", "first");
    let second = defer_write(&midge, "row-002", "second");
    assert_eq!(manifest(&midge).built_generation, before.built_generation);

    // Act
    finish_write(&midge, &first);
    finish_write(&midge, &second);
    let after = manifest(&midge);

    // Assert
    assert_eq!(metric(&midge, "full_rebuilds"), rebuilds);
    assert_eq!(after.built_generation, before.built_generation + 2);
    assert_eq!(bodies(&midge), ["first", "old", "second", "old"]);
    assert!(!midge.has_column_batch_maintenance_debt(COLLECTION).unwrap());
}

/// Refs #2050.
#[test]
fn should_repopulate_an_empty_column_index_incrementally() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    seed(&midge, 1);
    let before = manifest(&midge);
    let rebuilds = metric(&midge, "full_rebuilds");

    // Act
    assert!(midge.delete_document(COLLECTION, "row-000").unwrap());
    let empty = manifest(&midge);
    midge
        .put_document(
            COLLECTION,
            Some("row-001".to_owned()),
            json!({ "body": "new" }),
        )
        .unwrap();
    let after = manifest(&midge);

    // Assert
    assert_eq!(empty.segments, [] as [super::ColumnBatchSegmentMeta; 0]);
    assert_eq!(empty.source_row_count, 0);
    assert_eq!(metric(&midge, "full_rebuilds"), rebuilds);
    assert_eq!(after.source_row_count, 1);
    assert_eq!(after.segments[0].segment_id, before.next_segment_id);
    assert_eq!(bodies(&midge), ["new"]);
}

type BeforeColumnPublish = Box<dyn FnOnce(&Midge)>;

thread_local! {
    static BEFORE_COLUMN_PUBLISH: std::cell::RefCell<Option<BeforeColumnPublish>> =
        const { std::cell::RefCell::new(None) };
    static AFTER_COLUMN_REBUILD: std::cell::RefCell<Option<BeforeColumnPublish>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn before_column_publish(midge: &Midge) {
    if let Some(callback) = BEFORE_COLUMN_PUBLISH.with(|slot| slot.borrow_mut().take()) {
        callback(midge);
    }
}

pub(super) fn after_column_rebuild(midge: &Midge) {
    if let Some(callback) = AFTER_COLUMN_REBUILD.with(|slot| slot.borrow_mut().take()) {
        callback(midge);
    }
}

fn replace_debt_with_legacy_format(midge: &Midge, generation: u64) {
    let collection = midge.canonical_collection_name(COLLECTION);
    let mut tx = midge.begin_data_rw_tx_for(&collection).unwrap();
    Midge::record_column_batch_maintenance_debt_in_tx(&mut tx, &collection, generation).unwrap();
    tx.commit(midge.write_options_buffered()).unwrap();
}

/// Refs #2050.
#[test]
fn should_preserve_same_generation_replacement_column_debt() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    seed(&midge, 4);
    let before = manifest(&midge);
    let rebuilds = metric(&midge, "full_rebuilds");
    let report = defer_write(&midge, "row-000", "new");
    let generation = midge.collection_generation(COLLECTION).unwrap();
    BEFORE_COLUMN_PUBLISH.with(|slot| {
        slot.replace(Some(Box::new(move |midge| {
            replace_debt_with_legacy_format(midge, generation);
        })));
    });

    // Act
    let attempt =
        midge.complete_column_batch_maintenance(COLLECTION, generation, Some(&report.changed_ids));
    let after_attempt = manifest(&midge);
    let pending = midge.has_column_batch_maintenance_debt(COLLECTION).unwrap();
    finish_write(&midge, &report);

    // Assert
    assert!(matches!(
        attempt,
        Err(crate::adapter::CassieError::Native(
            cntryl_midge::MidgeError::WriteConflict(_)
        ))
    ));
    assert_eq!(after_attempt.built_generation, before.built_generation);
    assert!(pending);
    assert_eq!(metric(&midge, "full_rebuilds"), rebuilds + 1);
    assert_eq!(bodies(&midge), ["new", "old", "old", "old"]);
    assert!(!midge.has_column_batch_maintenance_debt(COLLECTION).unwrap());
}

/// Refs #2050.
#[test]
fn should_rebuild_when_legacy_column_debt_cannot_prove_all_changes() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    seed(&midge, 4);
    let rebuilds = metric(&midge, "full_rebuilds");
    defer_write(&midge, "row-000", "first");
    replace_debt_with_legacy_format(&midge, midge.collection_generation(COLLECTION).unwrap());
    let second = defer_write(&midge, "row-002", "second");

    // Act
    finish_write(&midge, &second);

    // Assert
    assert_eq!(metric(&midge, "full_rebuilds"), rebuilds + 1);
    assert_eq!(bodies(&midge), ["first", "old", "second", "old"]);
    assert!(!midge.has_column_batch_maintenance_debt(COLLECTION).unwrap());
}

/// Refs #2050.
#[test]
fn should_rebuild_a_stale_column_manifest_with_no_debt_marker() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let index = seed(&midge, 2);
    let rebuilds = metric(&midge, "full_rebuilds");
    let report = defer_write(&midge, "row-000", "new");
    let generation = midge.collection_generation(COLLECTION).unwrap();
    let mut tx = midge.begin_data_rw_tx_for(&index.collection).unwrap();
    tx.delete(Midge::maintenance_debt_key(
        &index.collection,
        "column_batch",
    ))
    .unwrap();
    tx.commit(midge.write_options_buffered()).unwrap();
    assert!(manifest(&midge).built_generation < generation);

    // Act
    finish_write(&midge, &report);

    // Assert
    assert_eq!(metric(&midge, "full_rebuilds"), rebuilds + 1);
    assert_eq!(manifest(&midge).built_generation, generation);
    assert_eq!(bodies(&midge), ["new", "old"]);
}

/// Refs #2050.
#[test]
fn should_keep_replacement_debt_when_only_one_index_rebuilt() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let index = seed(&midge, 2);
    create_index(&midge, SECOND_INDEX);
    let before = manifest(&midge).built_generation;
    let report = defer_write(&midge, "row-000", "new");
    let generation = midge.collection_generation(COLLECTION).unwrap();
    replace_debt_with_legacy_format(&midge, generation);
    AFTER_COLUMN_REBUILD.with(|slot| {
        slot.replace(Some(Box::new(move |midge| {
            midge
                .record_column_batch_failure(
                    &index.collection,
                    generation,
                    &CassieError::Execution("replacement debt".into()),
                )
                .unwrap();
        })));
    });

    // Act
    let attempt =
        midge.complete_column_batch_maintenance(COLLECTION, generation, Some(&report.changed_ids));
    let first = manifest(&midge).built_generation;
    let second = index_manifest(&midge, SECOND_INDEX).built_generation;
    let debt = midge
        .maintenance_debt_for(COLLECTION, "column_batch")
        .unwrap();
    let while_pending = midge
        .scan_column_batch_projected_rows(COLLECTION, 2, &["body".into()], None, None, None)
        .unwrap();
    finish_write(&midge, &report);

    // Assert
    assert!(matches!(
        attempt,
        Err(CassieError::Native(
            cntryl_midge::MidgeError::WriteConflict(_)
        ))
    ));
    assert_eq!(first.min(second), before);
    assert_eq!(first.max(second), generation);
    assert_eq!(debt.unwrap().retry_count, 1);
    assert!(matches!(
        while_pending,
        ColumnBatchScanDecision::Fallback(ColumnBatchScanFallbackReason::MaintenancePending)
    ));
    assert_eq!(manifest(&midge).built_generation, generation);
    assert_eq!(
        index_manifest(&midge, SECOND_INDEX).built_generation,
        generation
    );
    assert_eq!(bodies(&midge), ["new", "old"]);
    assert!(!midge.has_column_batch_maintenance_debt(COLLECTION).unwrap());
}

/// Refs #2050.
#[test]
fn should_keep_column_debt_when_rebuilt_manifest_no_longer_matches_definition() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    seed(&midge, 2);
    let report = defer_write(&midge, "row-000", "new");
    let generation = midge.collection_generation(COLLECTION).unwrap();
    replace_debt_with_legacy_format(&midge, generation);
    AFTER_COLUMN_REBUILD.with(|slot| {
        slot.replace(Some(Box::new(|midge| {
            midge
                .update_index_metadata(
                    COLLECTION,
                    INDEX,
                    |index| {
                        index.options.insert("segment_size".into(), "4".into());
                        Ok(())
                    },
                    |_| {},
                )
                .unwrap();
        })));
    });

    // Act
    let attempt =
        midge.complete_column_batch_maintenance(COLLECTION, generation, Some(&report.changed_ids));
    let published = manifest(&midge);
    let pending = midge.has_column_batch_maintenance_debt(COLLECTION).unwrap();
    finish_write(&midge, &report);

    // Assert
    assert!(matches!(
        attempt,
        Err(CassieError::Native(
            cntryl_midge::MidgeError::WriteConflict(_)
        ))
    ));
    assert!(pending);
    assert_eq!(published.built_generation, generation);
    assert_eq!(published.segment_size, 2);
    assert_eq!(manifest(&midge).segment_size, 4);
    assert_eq!(bodies(&midge), ["new", "old"]);
    assert!(!midge.has_column_batch_maintenance_debt(COLLECTION).unwrap());
}

/// Refs #2050.
#[test]
fn should_recover_complete_column_revisions_after_unknown_commit() {
    for applied in [false, true] {
        // Arrange
        let directory = std::env::temp_dir().join(format!(
            "cassie-column-publication-{}",
            uuid::Uuid::new_v4()
        ));
        let lease = std::time::Duration::from_secs(2);
        let midge = Midge::new_local_short_lease_for_test(&directory, "postgres", lease).unwrap();
        let index = seed(&midge, 4);
        let before = manifest(&midge);
        let (relation, storage) = Midge::column_batch_storage_ids(&index).unwrap();
        let segment = &before.segments[0];
        let retired = Midge::column_batch_row_ids_key(
            relation,
            storage,
            segment.segment_id,
            segment.revision,
        );
        let first = defer_write(&midge, "row-000", "first");
        defer_write(&midge, "row-002", "second");
        let generation = midge.collection_generation(COLLECTION).unwrap();
        if applied {
            crate::adapter::inject_native_commit_unknown_after_success();
        } else {
            crate::adapter::inject_native_commit_unknown_before_commit();
        }

        // Act
        let attempt = midge.complete_column_batch_maintenance(
            COLLECTION,
            generation,
            Some(&first.changed_ids),
        );
        drop(midge);
        let reopened =
            Midge::new_local_short_lease_for_test(&directory, "postgres", lease).unwrap();
        let pending = reopened
            .has_column_batch_maintenance_debt(COLLECTION)
            .unwrap();
        let recovered_generation = manifest(&reopened).built_generation;
        let retired_visible = reopened
            .begin_data_readonly_tx_for(&index.collection)
            .unwrap()
            .get(&retired)
            .unwrap()
            .is_some();
        reopened.retry_maintenance_debt().unwrap();

        // Assert
        assert!(matches!(
            attempt,
            Err(crate::adapter::CassieError::Native(
                cntryl_midge::MidgeError::OutcomeUnknown(_)
            ))
        ));
        assert_eq!(pending, !applied);
        assert_eq!(retired_visible, !applied);
        assert_eq!(
            recovered_generation,
            if applied {
                generation
            } else {
                before.built_generation
            }
        );
        assert_eq!(bodies(&reopened), ["first", "old", "second", "old"]);
        assert!(!reopened
            .has_column_batch_maintenance_debt(COLLECTION)
            .unwrap());
        drop(reopened);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
