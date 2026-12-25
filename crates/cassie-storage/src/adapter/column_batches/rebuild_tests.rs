use std::collections::BTreeMap;

use cassie_core::types::{DataType, FieldSchema, Schema};
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};

use super::rebuild::prepared_record_batches;
use super::{ColumnBatchScanDecision, IndexKind, IndexMeta, Midge};
use crate::adapter::QueryStorageRequest;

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
        &ExecutionSettings {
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
