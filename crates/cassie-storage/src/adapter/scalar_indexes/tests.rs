use super::*;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

#[test]
fn should_bound_prepared_scalar_index_publication_batches() {
    // Arrange
    let entry_count = 10_001;

    // Act
    let batches = scalar_index_build_ranges(entry_count)
        .map(|range| range.len())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(batches, vec![5_000, 5_000, 1]);
}

#[test]
fn should_flush_scalar_index_batches_at_bounded_intervals() {
    // Arrange
    let exact_interval_batch_count = 20;
    let partial_interval_batch_count = 10;

    // Act
    let exact_interval_flushes = (1..=exact_interval_batch_count)
        .filter(|batch_number| {
            should_flush_scalar_index_batch(*batch_number, exact_interval_batch_count)
        })
        .collect::<Vec<_>>();
    let partial_interval_flushes = (1..=partial_interval_batch_count)
        .filter(|batch_number| {
            should_flush_scalar_index_batch(*batch_number, partial_interval_batch_count)
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(exact_interval_flushes, vec![8, 16, 20]);
    assert_eq!(partial_interval_flushes, vec![8, 10]);
}

#[test]
fn should_serialize_scalar_index_rebuild_with_collection_writes() {
    // Arrange
    let midge = Arc::new(Midge::new_in_memory("postgres").expect("create Midge"));
    midge
        .create_collection(
            "scalar_reindex_gate",
            super::super::Schema {
                fields: vec![super::super::FieldSchema {
                    name: "value".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                }],
            },
        )
        .expect("create collection");
    midge
        .put_document(
            "scalar_reindex_gate",
            Some("row-1".to_string()),
            serde_json::json!({"value": "alpha"}),
        )
        .expect("seed collection row");
    let index = IndexMeta {
        definition_semantics_version: 0,
        collection: "scalar_reindex_gate".to_string(),
        name: "scalar_reindex_gate_value".to_string(),
        field: "value".to_string(),
        fields: vec!["value".to_string()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: std::collections::BTreeMap::new(),
    };
    midge.put_index(&index).expect("publish scalar index");
    let index = midge
        .get_index("scalar_reindex_gate", "scalar_reindex_gate_value")
        .expect("read scalar index")
        .expect("published scalar index");
    let collection = midge.canonical_collection_name(&index.collection);
    let gate = midge.collection_write_gate(&collection);
    let write_guard = gate.lock();
    let (started_tx, started_rx) = mpsc::channel();
    let (completed_tx, completed_rx) = mpsc::channel();
    let worker_midge = Arc::clone(&midge);
    let worker_gate = Arc::clone(&gate);

    let worker = thread::spawn(move || {
        started_tx
            .send(worker_gate.try_lock().is_none())
            .expect("signal that the collection gate is held");
        let result = worker_midge.rebuild_scalar_index_for_index(&index);
        completed_tx
            .send(result)
            .expect("signal scalar index rebuild finish");
    });
    let gate_was_held = started_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("rebuild worker should reach the gate check");

    // Act
    let early_result = completed_rx.recv_timeout(Duration::from_millis(100)).ok();
    let blocked_while_write_guard_held = early_result.is_none();
    drop(write_guard);
    let result = early_result.unwrap_or_else(|| {
        completed_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("rebuild should finish after the collection gate is released")
    });
    worker.join().expect("join scalar index rebuild worker");

    // Assert
    assert!(gate_was_held);
    assert!(blocked_while_write_guard_held);
    assert!(result.is_ok());
}

#[test]
fn should_not_rebuild_scalar_index_from_metadata_removed_before_gate_acquisition() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("create Midge");
    midge
        .create_collection(
            "scalar_reindex_removed_index",
            super::super::Schema {
                fields: vec![super::super::FieldSchema {
                    name: "value".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                }],
            },
        )
        .expect("create collection");
    midge
        .put_document(
            "scalar_reindex_removed_index",
            Some("row-1".to_string()),
            serde_json::json!({"value": "alpha"}),
        )
        .expect("seed collection row");
    let declared_index = IndexMeta {
        definition_semantics_version: 0,
        collection: "scalar_reindex_removed_index".to_string(),
        name: "scalar_reindex_removed_index_value".to_string(),
        field: "value".to_string(),
        fields: vec!["value".to_string()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: std::collections::BTreeMap::new(),
    };
    midge
        .put_index(&declared_index)
        .expect("publish scalar index");
    let stale_index = midge
        .get_index(
            "scalar_reindex_removed_index",
            "scalar_reindex_removed_index_value",
        )
        .expect("read scalar index")
        .expect("published scalar index");
    let (relation_id, index_id) =
        Midge::scalar_index_storage_ids(&stale_index).expect("read scalar index storage identity");
    let index_prefix = Midge::scalar_index_data_prefix(relation_id, index_id);
    midge
        .delete_index(
            "scalar_reindex_removed_index",
            "scalar_reindex_removed_index_value",
        )
        .expect("drop the index after the caller has read its metadata");

    // Act
    midge
        .rebuild_scalar_index_for_index(&stale_index)
        .expect("rebuild after the index has been dropped");
    let remaining_entries = midge
        .raw_scan_prefix_for_collection("scalar_reindex_removed_index", &index_prefix)
        .expect("inspect the dropped index's storage prefix");
    let remaining_metadata = midge
        .get_index(
            "scalar_reindex_removed_index",
            "scalar_reindex_removed_index_value",
        )
        .expect("check index catalog after the drop");

    // Assert
    assert!(remaining_metadata.is_none());
    assert_eq!(remaining_entries, Vec::new());
}
