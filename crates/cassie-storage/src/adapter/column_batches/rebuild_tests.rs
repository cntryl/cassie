use std::collections::BTreeMap;

use cassie_core::types::{DataType, FieldSchema, Schema};
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};

use super::rebuild::prepared_record_batches;
use super::{ColumnBatchScanDecision, IndexKind, IndexMeta, Midge};
use crate::adapter::{
    CassieError, ColumnBatchScanFallbackReason, NativePublicationControlScope, QueryStorageRequest,
    StorageFamily,
};

#[test]
fn should_split_prepared_column_records_at_the_native_validation_byte_budget() {
    // Arrange
    let small = [0; 20];
    let large = [0; 1_200];
    let budget = 1_066;
    let records = [small.as_slice(), &small, &small, &large, &small]
        .into_iter()
        .enumerate()
        .map(|(index, bytes)| {
            (
                vec![u8::try_from(index).expect("small fixture index")],
                bytes,
            )
        });

    // Act
    let batches = prepared_record_batches(records, budget).collect::<Vec<_>>();

    // Assert
    assert_eq!(
        batches.iter().map(Vec::len).collect::<Vec<_>>(),
        [2, 1, 1, 1]
    );
    assert_eq!(
        batches
            .into_iter()
            .flatten()
            .map(|(key, _)| key)
            .collect::<Vec<_>>(),
        [vec![0], vec![1], vec![2], vec![3], vec![4]],
    );
}

fn column_source(midge: &Midge, table: &str) -> IndexMeta {
    let collection = midge.canonical_collection_name(table);
    midge
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "body".into(),
                    data_type: DataType::Text,
                    nullable: false,
                }],
            },
        )
        .unwrap();
    midge
        .put_document(
            &collection,
            Some("a".into()),
            serde_json::json!({"body": "old"}),
        )
        .unwrap();
    IndexMeta {
        definition_semantics_version: 1,
        collection,
        name: "body_idx".into(),
        field: "body".into(),
        fields: vec!["body".into()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Column,
        unique: false,
        options: BTreeMap::from([("segment_size".into(), "2".into())]),
    }
}

fn unsupported_definition(midge: &Midge, mut index: IndexMeta) {
    index.definition_semantics_version = 99;
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::index_key(&index.collection, &index.name),
            &serde_json::to_vec(&index).unwrap(),
        )
        .unwrap();
}

fn scan_body(midge: &Midge, collection: &str) -> ColumnBatchScanDecision {
    midge
        .scan_column_batch_projected_rows(collection, 2, &["body".into()], None, None, None)
        .unwrap()
}

/// Refs #2068. An unsupported sibling definition is a witness for global decoding.
#[test]
fn should_confine_column_maintenance_to_the_written_collection() {
    for indexed in [false, true] {
        // Arrange
        let midge = Midge::new_in_memory("postgres").unwrap();
        let target = column_source(&midge, "items");
        if indexed {
            midge.put_index(&target).unwrap();
        }
        let sibling = column_source(&midge, "items_other");
        unsupported_definition(&midge, sibling);
        assert!(matches!(
            midge.list_indexes(),
            Err(CassieError::Unsupported(_))
        ));
        let before = midge.column_batch_operational_metrics();

        // Act
        midge
            .put_document(
                &target.collection,
                Some("a".into()),
                serde_json::json!({"body": "new"}),
            )
            .unwrap();
        let after = midge.column_batch_operational_metrics();

        // Assert
        assert!(!midge
            .has_column_batch_maintenance_debt(&target.collection)
            .unwrap());
        assert_eq!(after["full_rebuilds"], before["full_rebuilds"]);
        let rewrites = after["segment_rewrites"].as_u64().unwrap()
            - before["segment_rewrites"].as_u64().unwrap();
        assert_eq!(rewrites, u64::from(indexed));
        let decision = scan_body(&midge, &target.collection);
        if indexed {
            let ColumnBatchScanDecision::Hit(result) = decision else {
                panic!("the target index must be current");
            };
            assert_eq!(result.batches[0][0].payload["body"], "new");
        } else {
            assert!(matches!(
                decision,
                ColumnBatchScanDecision::Fallback(ColumnBatchScanFallbackReason::NoCoveringIndex)
            ));
        }
    }
}

/// Refs #2068.
#[test]
fn should_rebuild_only_local_indexes_when_retrying_column_debt() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let target = column_source(&midge, "items");
    midge.put_index(&target).unwrap();
    let sibling = column_source(&midge, "items_other");
    unsupported_definition(&midge, sibling);
    crate::adapter::set_column_batch_maintenance_failure_point(true);
    midge
        .put_document(
            &target.collection,
            Some("a".into()),
            serde_json::json!({"body": "new"}),
        )
        .unwrap();
    assert!(midge
        .has_column_batch_maintenance_debt(&target.collection)
        .unwrap());

    // Act
    midge.retry_maintenance_debt().unwrap();

    // Assert
    assert!(!midge
        .has_column_batch_maintenance_debt(&target.collection)
        .unwrap());
    let ColumnBatchScanDecision::Hit(result) = scan_body(&midge, &target.collection) else {
        panic!("debt repair must restore the index");
    };
    assert_eq!(result.batches[0][0].payload["body"], "new");
}

/// Refs #2068.
#[test]
fn should_preserve_column_debt_for_an_unsupported_local_definition() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let target = column_source(&midge, "items");
    midge.put_index(&target).unwrap();
    let collection = target.collection.clone();
    unsupported_definition(&midge, target);

    // Act
    let result = midge.refresh_document_maintenance_after_commit(&collection, 0, &["a".into()]);
    midge.retry_maintenance_debt().unwrap();

    // Assert
    assert!(matches!(result, Err(CassieError::Unsupported(_))));
    assert!(midge
        .has_column_batch_maintenance_debt(&collection)
        .unwrap());
}

/// Refs #2068.
#[test]
fn should_leave_prepared_column_chunks_hidden_until_generation_checked_publication() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let target = column_source(&midge, "items");
    let (obsolete, _) = stage_interrupted_column_index(&midge, &target);

    // Act
    midge
        .put_document(
            &target.collection,
            Some("a".into()),
            serde_json::json!({"body": "new"}),
        )
        .unwrap();
    let hidden = scan_body(&midge, &target.collection);
    let staged = midge
        .begin_data_readonly_tx_for(&target.collection)
        .unwrap()
        .get(&obsolete)
        .unwrap();
    midge.replay_pending_index_publications().unwrap();

    // Assert
    assert!(matches!(
        hidden,
        ColumnBatchScanDecision::Fallback(ColumnBatchScanFallbackReason::NoCoveringIndex)
    ));
    assert_eq!(staged.as_deref(), Some(b"interrupted build".as_slice()));
    let ColumnBatchScanDecision::Hit(result) = scan_body(&midge, &target.collection) else {
        panic!("publication must cover the changed row");
    };
    assert_eq!(result.batches[0][0].payload["body"], "new");
}

#[test]
fn should_replay_interrupted_column_chunks_before_exposing_the_index() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("open memory storage");
    let collection = midge.canonical_collection_name("column_replay_rows");
    midge
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "body".into(),
                    data_type: DataType::Text,
                    nullable: false,
                }],
            },
        )
        .expect("create source collection");
    for (id, body) in [("a", "first"), ("b", "second"), ("c", "third")] {
        midge
            .put_document(
                &collection,
                Some(id.into()),
                serde_json::json!({"body": body}),
            )
            .expect("seed authoritative row");
    }
    let name = "prepared_column_idx";
    let index = IndexMeta {
        definition_semantics_version: 1,
        collection: collection.clone(),
        name: name.into(),
        field: "body".into(),
        fields: vec!["body".into()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Column,
        unique: false,
        options: BTreeMap::from([("segment_size".into(), "2".into())]),
    };
    let (obsolete_key, neighbor_key) = stage_interrupted_column_index(&midge, &index);
    assert!(midge.get_index(&collection, name).unwrap().is_none());
    assert!(midge
        .get_column_batch_metadata(&collection, name)
        .unwrap()
        .is_none());

    // Act
    midge
        .replay_pending_index_publications()
        .expect("replay hidden chunks and publish the index");

    // Assert
    assert!(!midge
        .has_persisted_index_publication(&collection, name)
        .unwrap());
    let tx = midge.begin_data_readonly_tx_for(&collection).unwrap();
    assert!(tx.get(&obsolete_key).unwrap().is_none());
    assert_eq!(
        tx.get(&neighbor_key).unwrap().as_deref(),
        Some(b"interrupted build".as_slice()),
    );
    drop(tx);
    let metadata = midge
        .get_column_batch_metadata(&collection, name)
        .unwrap()
        .unwrap();
    assert_eq!(metadata.source_row_count, 3);
    assert_eq!(
        metadata
            .segments
            .iter()
            .map(|segment| segment.row_count)
            .collect::<Vec<_>>(),
        [2, 1]
    );
    let decision = midge
        .scan_column_batch_projected_rows(&collection, 2, &["body".into()], None, None, None)
        .expect("read the rebuilt chunks");
    let ColumnBatchScanDecision::Hit(result) = decision else {
        panic!("the recovered index must cover the column");
    };
    let rows = result
        .batches
        .into_iter()
        .flatten()
        .map(|row| (row.id, row.payload["body"].clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            (String::from("a"), serde_json::json!("first")),
            (String::from("b"), serde_json::json!("second")),
            (String::from("c"), serde_json::json!("third")),
        ],
    );
}

fn stage_interrupted_column_index(midge: &Midge, index: &IndexMeta) -> (Vec<u8>, Vec<u8>) {
    let collection = &index.collection;
    let gate = midge.collection_write_gate(collection);
    let _guard = gate.lock();
    let index = midge
        .prepare_index_metadata(index)
        .expect("allocate fresh index identity");
    midge
        .prepare_index_publication(&index)
        .expect("persist recovery intent");
    let relation = index.relation_id().expect("relation identity");
    let storage = index.storage_id().expect("index storage identity");
    let obsolete = Midge::column_batch_field_key(relation, storage, 2, 1, "body");
    let neighbor = Midge::column_batch_field_key(relation, storage + 1, 2, 1, "body");
    let mut tx = midge
        .begin_data_rw_tx_for(collection)
        .expect("open staging transaction");
    for key in [
        Midge::column_batch_field_key(relation, storage, 0, 1, "body"),
        obsolete.clone(),
        Midge::column_batch_metadata_key(relation, storage),
        neighbor.clone(),
    ] {
        tx.put(key, b"interrupted build".to_vec(), None)
            .expect("stage partial bytes");
    }
    tx.commit(midge.write_options_buffered())
        .expect("commit incomplete staging");
    (obsolete, neighbor)
}

#[test]
fn should_refuse_streaming_restore_rebuild_before_reading_without_memory() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("open memory storage");
    let collection = midge.canonical_collection_name("restore_memory_rows");
    midge
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "body".into(),
                    data_type: DataType::Text,
                    nullable: false,
                }],
            },
        )
        .expect("create source");
    midge
        .put_document(
            &collection,
            Some("row".into()),
            serde_json::json!({"body": "value"}),
        )
        .expect("seed row");
    let index = IndexMeta {
        definition_semantics_version: 1,
        collection: collection.clone(),
        name: "restore_memory_idx".into(),
        field: "body".into(),
        fields: vec!["body".into()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Column,
        unique: false,
        options: BTreeMap::from([("segment_size".into(), "1".into())]),
    };
    let index = midge
        .prepare_index_metadata(&index)
        .expect("allocate index identity");
    let controls = QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_memory_budget_bytes: 1,
            ..ExecutionSettings::default()
        },
        std::time::Instant::now(),
    );
    let scans = midge.query_scan_entries_for_diagnostics();

    // Act
    let result = midge.rebuild_staged_column_batch_index(&index, &controls.storage_request());

    // Assert
    assert!(matches!(
        result,
        Err(crate::adapter::CassieError::ResourceLimit(_))
    ));
    assert_eq!(midge.query_scan_entries_for_diagnostics(), scans);
}

/// A table of 32 kB with an index definition that puts all rows in one segment.
fn wide_source(midge: &Midge, table: &str) -> IndexMeta {
    let mut index = column_source(midge, table);
    for id in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        midge
            .put_document(
                &index.collection,
                Some(id.into()),
                serde_json::json!({"body": id.repeat(4_096)}),
            )
            .expect("seed wide row");
    }
    index.options = BTreeMap::from([("segment_size".into(), "8".into())]);
    index
}

/// Runs `work` as a statement with `budget` bytes, and returns its peak.
fn within_budget<T>(budget: usize, work: impl FnOnce() -> T) -> (T, usize) {
    let controls = QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_memory_budget_bytes: budget,
            ..ExecutionSettings::default()
        },
        std::time::Instant::now(),
    );
    let result = {
        let _scope = NativePublicationControlScope::enter(Some(&controls.storage_request()));
        work()
    };
    (result, controls.peak_query_memory_bytes())
}

/// Refs #2808.
#[test]
fn should_build_a_refused_column_index_once_the_budget_is_larger() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("open memory storage");
    let index = wide_source(&midge, "wide_items");
    let larger = 4 * 1_024 * 1_024;

    // Act
    let (refused, _) = within_budget(16 * 1_024, || midge.put_index(&index));
    let listed = midge.get_index(&index.collection, &index.name).unwrap();
    let pending = midge
        .has_persisted_index_publication(&index.collection, &index.name)
        .unwrap();
    let (built, peak) = within_budget(larger, || midge.put_index(&index));

    // Assert
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    assert!(listed.is_none());
    assert!(!pending);
    built.expect("the larger budget holds the segment");
    assert!((32 * 1_024..=larger).contains(&peak), "peak of {peak}");
    let metadata = midge
        .get_column_batch_metadata(&index.collection, &index.name)
        .unwrap()
        .expect("the published manifest");
    assert_eq!(metadata.source_row_count, 8);
}

/// Refs #2808.
#[test]
fn should_keep_derived_data_when_its_repair_is_refused_memory() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("open memory storage");
    let index = wide_source(&midge, "wide_items");
    midge.put_index(&index).expect("build the index");
    let root = || midge.root_hash(&index.collection).unwrap().unwrap().digest;
    let before = root();

    // Act
    let (columns, _) = within_budget(16 * 1_024, || {
        midge.rebuild_column_batches_for_collection(&index.collection)
    });
    let (hashes, _) = within_budget(4 * 1_024, || {
        midge.repair_projection_hashes(&index.collection)
    });

    // Assert
    assert!(matches!(columns, Err(CassieError::ResourceLimit(_))));
    assert!(matches!(hashes, Err(CassieError::ResourceLimit(_))));
    assert_eq!(root(), before);
    assert!(matches!(
        scan_body(&midge, &index.collection),
        ColumnBatchScanDecision::Hit(_)
    ));
}

/// The budget of a statement, a third of what the rows of [`published_index`]
/// take four times.
const INDEX_BUDGET: usize = 1_024 * 1_024;

/// An index with segments of 20 rows over 400 rows of 1 kB, and the keys that it
/// stores. The last row takes `last_row` bytes.
fn published_index(midge: &Midge, last_row: usize) -> (IndexMeta, Vec<Vec<u8>>) {
    let mut index = column_source(midge, "wide_items");
    index.options = BTreeMap::from([("segment_size".into(), "20".into())]);
    for id in 0..400 {
        let bytes = if id == 399 { last_row } else { 1_024 };
        midge
            .put_document(
                &index.collection,
                Some(format!("row-{id:03}")),
                serde_json::json!({"body": "x".repeat(bytes)}),
            )
            .expect("seed wide row");
    }
    midge.put_index(&index).expect("build the index");
    let keys = stored_index_keys(midge, &index);
    (index, keys)
}

fn stored_index_keys(midge: &Midge, index: &IndexMeta) -> Vec<Vec<u8>> {
    let stored = midge
        .get_index(&index.collection, &index.name)
        .unwrap()
        .expect("the published index");
    let (relation, index) = Midge::column_batch_storage_ids(&stored).unwrap();
    midge
        .raw_scan_prefix_for_collection(
            &stored.collection,
            &Midge::column_batch_index_prefix(relation, index),
        )
        .unwrap()
        .into_iter()
        .map(|(key, _)| key)
        .collect()
}

fn indexed_rows(midge: &Midge, index: &IndexMeta) -> usize {
    let ColumnBatchScanDecision::Hit(result) = scan_body(midge, &index.collection) else {
        panic!("the index must cover the column");
    };
    result.batches.iter().map(Vec::len).sum()
}

/// Refs #2808.
#[test]
fn should_repair_a_column_index_that_is_larger_than_the_budget() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("open memory storage");
    let (index, before) = published_index(&midge, 1_024);

    // Act
    let (repaired, peak) = within_budget(INDEX_BUDGET, || {
        midge.rebuild_column_batches_for_collection(&index.collection)
    });

    // Assert
    assert_eq!(repaired.expect("one segment fits the budget"), 1);
    assert!(peak <= INDEX_BUDGET, "peak of {peak}");
    assert_eq!(indexed_rows(&midge, &index), 401);
    // The old segments are gone, and the new ones have other ids.
    let after = stored_index_keys(&midge, &index);
    assert_eq!(after.len(), before.len());
    assert_ne!(after, before);
}

/// Refs #2808.
#[test]
fn should_keep_reading_a_column_index_whose_repair_stopped_halfway() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("open memory storage");
    let (index, before) = published_index(&midge, 1_024 * 1_024);

    // Act
    let (refused, _) = within_budget(INDEX_BUDGET, || {
        midge.rebuild_column_batches_for_collection(&index.collection)
    });

    // Assert
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    assert_eq!(indexed_rows(&midge, &index), 401);
    assert_eq!(stored_index_keys(&midge, &index), before);
}
