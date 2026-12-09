use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use super::{
    document_write_storage_failures_remaining, set_document_write_storage_failures,
    set_projection_output_failure_point, DocumentWriteStorageFailure, FieldSchema, Midge,
    ProjectionOutputFailurePoint, Schema,
};

type RootPublicationPause = Box<dyn FnOnce()>;
thread_local! {
    static BEFORE_REPLAYABLE_ROOT_COMMIT: std::cell::RefCell<Option<RootPublicationPause>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn pause_before_replayable_root_commit() {
    if let Some(pause) = BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| slot.borrow_mut().take()) {
        pause();
    }
}

#[test]
fn should_keep_staged_hash_publication_on_the_existing_nonnative_path() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let collection = midge.canonical_collection_name("staged_root");
    midge
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_owned(),
                    data_type: cassie_core::types::DataType::Text,
                    nullable: false,
                }],
            },
        )
        .unwrap();
    midge
        .put_document(
            &collection,
            Some("one".into()),
            serde_json::json!({"value": "one"}),
        )
        .unwrap();
    let original = midge.root_hash(&collection).unwrap().unwrap();
    let relation = midge.row_schema(&collection).unwrap().relation_id;
    let overlay = Arc::new(parking_lot::Mutex::new(super::StorageOverlay::default()));
    let reached = std::rc::Rc::new(std::cell::Cell::new(false));
    let reached_hook = std::rc::Rc::clone(&reached);
    BEFORE_REPLAYABLE_ROOT_COMMIT
        .with(|slot| slot.replace(Some(Box::new(move || reached_hook.set(true)))));

    // Act
    let scope = midge
        .enter_transactional_ddl_scope("postgres", Arc::clone(&overlay), true)
        .unwrap();
    let result = midge.rebuild_projection_hashes_inner(&collection, Some(relation));
    drop(scope);
    BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| {
        slot.borrow_mut().take();
    });

    // Assert
    assert!(result.is_ok());
    assert!(
        !reached.get(),
        "native-only combined publication must not run"
    );
    assert!(overlay
        .lock()
        .changes
        .contains_key(&Midge::root_hash_key(&collection)));
    assert!(overlay
        .lock()
        .changes
        .contains_key(&Midge::projection_key(&collection)));
    assert_eq!(
        midge.root_hash(&collection).unwrap().unwrap().digest,
        original.digest
    );
}

#[test]
fn should_quarantine_unknown_replayable_root_publication_before_or_after_commit() {
    for after_success in [false, true] {
        // Arrange
        let midge = Midge::new_in_memory("postgres").unwrap();
        let collection = midge.canonical_collection_name("unknown_root");
        midge
            .create_collection(
                &collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "value".to_owned(),
                        data_type: cassie_core::types::DataType::Text,
                        nullable: false,
                    }],
                },
            )
            .unwrap();
        midge
            .put_document(
                &collection,
                Some("one".into()),
                serde_json::json!({"value": "one"}),
            )
            .unwrap();
        let relation = midge.row_schema(&collection).unwrap().relation_id;
        BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| {
            slot.replace(Some(Box::new(move || {
                if after_success {
                    super::inject_native_commit_unknown_after_success();
                } else {
                    super::inject_native_commit_unknown_before_commit();
                }
            })))
        });

        // Act
        let result = midge.rebuild_projection_hashes_inner(&collection, Some(relation));
        let subsequent = midge.check_storage_recovery_required();

        // Assert
        assert!(result.is_err(), "after_success={after_success}");
        assert!(subsequent.is_err(), "after_success={after_success}");
    }
}

#[test]
fn should_repair_replayable_hash_debt_after_reopening_an_unknown_publication() {
    for after_success in [false, true] {
        // Arrange
        let path =
            std::env::temp_dir().join(format!("cassie-unknown-hash-{}", uuid::Uuid::new_v4()));
        let midge =
            Midge::new_local_short_lease_for_test(&path, "postgres", Duration::from_secs(2))
                .unwrap();
        let collection = midge.canonical_collection_name("unknown_hash_reopen");
        midge
            .create_collection(
                &collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "value".to_owned(),
                        data_type: cassie_core::types::DataType::Text,
                        nullable: false,
                    }],
                },
            )
            .unwrap();
        midge
            .put_document(
                &collection,
                Some("one".into()),
                serde_json::json!({"value": "one"}),
            )
            .unwrap();
        let relation = midge.row_schema(&collection).unwrap().relation_id;
        let generation = midge.collection_generation(&collection).unwrap();
        let mut debt = midge.begin_data_rw_tx_for(&collection).unwrap();
        Midge::record_projection_hash_maintenance_debt_in_tx(&mut debt, &collection, generation)
            .unwrap();
        debt.commit(midge.write_options_buffered()).unwrap();
        BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| {
            slot.replace(Some(Box::new(move || {
                if after_success {
                    super::inject_native_commit_unknown_after_success();
                } else {
                    super::inject_native_commit_unknown_before_commit();
                }
            })))
        });
        assert!(midge
            .rebuild_projection_hashes_inner(&collection, Some(relation))
            .is_err());
        assert!(midge.check_storage_recovery_required().is_err());
        drop(midge);

        // Act
        let reopened =
            Midge::new_local_short_lease_for_test(&path, "postgres", Duration::from_secs(2))
                .unwrap();
        let debt_before_repair = reopened
            .has_projection_hash_maintenance_debt(&collection)
            .unwrap();
        let manifest_before_repair = reopened.projection_manifest_snapshot(&collection, true);
        let ranges_before_repair = reopened.list_range_hashes(&collection);
        let metadata_before_repair = reopened.projection_metadata(&collection);
        reopened.retry_maintenance_debt().unwrap();
        let manifest = reopened
            .projection_manifest_snapshot(&collection, true)
            .unwrap();

        // Assert
        assert!(debt_before_repair, "after_success={after_success}");
        assert!(
            manifest_before_repair.is_err(),
            "after_success={after_success}"
        );
        assert!(
            ranges_before_repair.is_err(),
            "after_success={after_success}"
        );
        assert!(metadata_before_repair.unwrap().is_some());
        let root = manifest.root.expect("repaired root");
        assert_eq!(root.row_count, 1);
        assert_eq!(manifest.metadata.hashes.root.digest, Some(root.digest));
        assert!(!reopened
            .has_projection_hash_maintenance_debt(&collection)
            .unwrap());
    }
}

#[test]
fn should_reject_hash_reads_while_their_snapshot_contains_projection_debt() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let collection = midge.canonical_collection_name("pending_hash_reads");
    midge
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_owned(),
                    data_type: cassie_core::types::DataType::Text,
                    nullable: false,
                }],
            },
        )
        .unwrap();
    midge
        .put_document(
            &collection,
            Some("one".into()),
            serde_json::json!({"value": "one"}),
        )
        .unwrap();
    assert!(!midge.list_range_hashes(&collection).unwrap().is_empty());
    let generation = midge.collection_generation(&collection).unwrap();
    let mut tx = midge.begin_data_rw_tx_for(&collection).unwrap();
    Midge::record_projection_hash_maintenance_debt_in_tx(&mut tx, &collection, generation).unwrap();
    tx.commit(midge.write_options_buffered()).unwrap();

    // Act
    let manifest = midge.projection_manifest_snapshot(&collection, true);
    let ranges = midge.list_range_hashes(&collection);
    let rows = midge.list_row_hashes(&collection);
    let row = midge.row_hash(&collection, "one");
    let root = midge.root_hash(&collection);

    // Assert
    assert!(manifest.is_err());
    assert!(ranges.is_err());
    assert!(rows.is_err());
    assert!(row.is_err());
    assert!(root.unwrap().is_none());
    assert!(midge.projection_metadata(&collection).unwrap().is_some());
    midge.retry_maintenance_debt().unwrap();
    let repaired = midge
        .projection_manifest_snapshot(&collection, true)
        .unwrap();
    assert_eq!(repaired.root.unwrap().row_count, 1);
    assert_eq!(repaired.rows.len(), 1);
    assert!(!midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}

#[test]
fn should_check_debt_in_the_same_snapshot_as_hash_reads() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let collection = midge.canonical_collection_name("snapshot_hash_debt");
    midge
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_owned(),
                    data_type: cassie_core::types::DataType::Text,
                    nullable: false,
                }],
            },
        )
        .unwrap();
    midge
        .put_document(
            &collection,
            Some("one".into()),
            serde_json::json!({"value": "one"}),
        )
        .unwrap();
    let snapshot = midge.begin_data_readonly_tx_for(&collection).unwrap();
    super::verification::require_complete_hashes(&snapshot, &collection).unwrap();
    let generation = midge.collection_generation(&collection).unwrap();

    // Act
    let mut writer = midge.begin_data_rw_tx_for(&collection).unwrap();
    Midge::record_projection_hash_maintenance_debt_in_tx(&mut writer, &collection, generation)
        .unwrap();
    writer.commit(midge.write_options_buffered()).unwrap();

    // Assert
    assert!(super::verification::require_complete_hashes(&snapshot, &collection).is_ok());
    let fresh = midge.begin_data_readonly_tx_for(&collection).unwrap();
    assert!(super::verification::require_complete_hashes(&fresh, &collection).is_err());
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
}

#[test]
fn should_allow_stale_large_projection_without_hash_debt() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let collection = midge.canonical_collection_name("large_stale_hashes");
    midge
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_owned(),
                    data_type: cassie_core::types::DataType::Text,
                    nullable: false,
                }],
            },
        )
        .unwrap();
    let rows = (0..513)
        .map(|index| {
            (
                Some(format!("row-{index:04}")),
                serde_json::json!({"value": "x"}),
            )
        })
        .collect();

    // Act
    midge.put_documents(&collection, rows).unwrap();
    let manifest = midge
        .projection_manifest_snapshot(&collection, true)
        .unwrap();

    // Assert
    assert!(!midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
    assert_eq!(manifest.metadata.hashes.rows.row_count, 513);
    assert_eq!(
        manifest.metadata.hashes.ranges.state,
        crate::catalog::ProjectionVerificationState::Stale
    );
    assert!(manifest.root.is_none());
    assert!(midge.list_range_hashes(&collection).is_ok());
}

#[test]
fn should_check_debt_on_the_active_projection_output() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let source = midge.canonical_collection_name("alias_source");
    let output = midge.canonical_collection_name("alias_output");
    for collection in [&source, &output] {
        midge
            .create_collection(
                collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "value".to_owned(),
                        data_type: cassie_core::types::DataType::Text,
                        nullable: false,
                    }],
                },
            )
            .unwrap();
    }
    midge
        .put_document(
            &output,
            Some("one".into()),
            serde_json::json!({"value": "one"}),
        )
        .unwrap();
    let mut metadata = midge
        .projection_metadata(&source)
        .unwrap()
        .unwrap_or_else(|| super::ProjectionMeta::new(&source, 1));
    metadata.active_version = Some("v1".to_owned());
    metadata
        .versions
        .push(cassie_core::catalog::ProjectionVersionMeta {
            version_id: "v1".to_owned(),
            output_collection: output.clone(),
            definition_fingerprint: 0,
            source_schema_epoch: 1,
            state: cassie_core::catalog::ProjectionVersionState::Active,
            created_ms: 0,
            activated_ms: Some(0),
            retired_ms: None,
            last_error: None,
            verification: cassie_core::catalog::ProjectionRebuildVerificationMeta::default(),
            source_generations: None,
        });
    midge.put_projection_metadata(&metadata).unwrap();
    let mut source_tx = midge.begin_data_rw_tx_for(&source).unwrap();
    Midge::record_projection_hash_maintenance_debt_in_tx(
        &mut source_tx,
        &source,
        midge.collection_generation(&source).unwrap(),
    )
    .unwrap();
    source_tx.commit(midge.write_options_buffered()).unwrap();

    // Act
    let source_debt_only = midge.projection_manifest_snapshot(&source, true);
    let mut output_tx = midge.begin_data_rw_tx_for(&output).unwrap();
    Midge::record_projection_hash_maintenance_debt_in_tx(
        &mut output_tx,
        &output,
        midge.collection_generation(&output).unwrap(),
    )
    .unwrap();
    output_tx.commit(midge.write_options_buffered()).unwrap();
    let output_debt = midge.projection_manifest_snapshot(&source, true);

    // Assert
    assert_eq!(source_debt_only.unwrap().rows.len(), 1);
    assert!(output_debt.is_err());
}

#[test]
fn should_not_overwrite_metadata_changed_after_the_replayable_root_snapshot() {
    for missing_metadata in [false, true] {
        // Arrange
        let midge = Arc::new(Midge::new_in_memory("postgres").unwrap());
        let collection = midge.canonical_collection_name("root_metadata_race");
        midge
            .create_collection(
                &collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "value".to_owned(),
                        data_type: cassie_core::types::DataType::Text,
                        nullable: false,
                    }],
                },
            )
            .unwrap();
        midge
            .put_document(
                &collection,
                Some("one".into()),
                serde_json::json!({"value": "one"}),
            )
            .unwrap();
        let relation = midge.row_schema(&collection).unwrap().relation_id;
        if missing_metadata {
            let mut tx = midge.begin_data_rw_tx_for(&collection).unwrap();
            tx.delete(Midge::projection_key(&collection)).unwrap();
            tx.commit(midge.write_options_buffered()).unwrap();
        }
        let (paused_tx, paused_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();

        // Act
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| {
                    slot.replace(Some(Box::new(move || {
                        paused_tx.send(()).unwrap();
                        resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    })))
                });
                midge.rebuild_projection_hashes_inner(&collection, Some(relation))
            });
            paused_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("metadata snapshot captured");
            let mut metadata = midge
                .projection_metadata(&collection)
                .unwrap()
                .unwrap_or_else(|| {
                    super::ProjectionMeta::new(
                        &collection,
                        midge.row_schema(&collection).unwrap().schema_version,
                    )
                });
            metadata.source_checkpoint = Some("concurrent-checkpoint".into());
            midge.put_projection_metadata(&metadata).unwrap();
            resume_tx.send(()).unwrap();
            worker.join().unwrap()
        });
        let latest = midge.projection_metadata(&collection).unwrap().unwrap();
        let root_after_conflict = midge.root_hash(&collection).unwrap();
        midge.rebuild_projection_hashes(&collection).unwrap();

        // Assert
        assert!(result.is_err());
        assert!(root_after_conflict.is_none());
        assert_eq!(
            latest.source_checkpoint.as_deref(),
            Some("concurrent-checkpoint")
        );
        assert_eq!(
            midge
                .projection_metadata(&collection)
                .unwrap()
                .unwrap()
                .source_checkpoint
                .as_deref(),
            Some("concurrent-checkpoint")
        );
        assert!(midge.root_hash(&collection).unwrap().is_some());
    }
}

#[test]
fn should_reject_replayable_root_if_generation_or_relation_changes_before_commit() {
    for replace_relation in [false, true] {
        // Arrange
        let midge = Arc::new(Midge::new_in_memory("postgres").unwrap());
        let collection = midge.canonical_collection_name("root_identity_race");
        midge
            .create_collection(
                &collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "value".to_owned(),
                        data_type: cassie_core::types::DataType::Text,
                        nullable: false,
                    }],
                },
            )
            .unwrap();
        midge
            .put_document(
                &collection,
                Some("one".into()),
                serde_json::json!({"value": "one"}),
            )
            .unwrap();
        let mut schema = midge.row_schema(&collection).unwrap();
        let relation = schema.relation_id;
        let generation = midge.collection_generation(&collection).unwrap();
        let (paused_tx, paused_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();

        // Act
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| {
                    slot.replace(Some(Box::new(move || {
                        paused_tx.send(()).unwrap();
                        resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    })))
                });
                midge.rebuild_projection_hashes_inner(&collection, Some(relation))
            });
            paused_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("root snapshot captured");
            let mut tx = midge.begin_data_rw_tx_for(&collection).unwrap();
            if replace_relation {
                schema.relation_id += 1;
                tx.put(
                    Midge::row_schema_key(&collection),
                    serde_json::to_vec(&schema).unwrap(),
                    None,
                )
                .unwrap();
            } else {
                tx.put(
                    Midge::collection_generation_key(&collection),
                    (generation + 1).to_be_bytes().to_vec(),
                    None,
                )
                .unwrap();
            }
            tx.commit(midge.write_options_buffered()).unwrap();
            resume_tx.send(()).unwrap();
            worker.join().unwrap()
        });

        // Assert
        assert!(result.is_err(), "replace_relation={replace_relation}");
        assert!(midge.root_hash(&collection).unwrap().is_none());
    }
}

#[test]
fn should_bound_fresh_projection_output_write_batches() {
    // Arrange
    let row_count = 5_001;

    // Act
    let batches = super::verification::storage::write_ranges(
        row_count,
        super::verification::PROJECTION_OUTPUT_WRITE_BATCH_SIZE,
    )
    .map(|range| range.len())
    .collect::<Vec<_>>();

    // Assert
    assert_eq!(batches, vec![1_000, 1_000, 1_000, 1_000, 1_000, 1]);
}

#[test]
fn should_flush_fresh_projection_output_at_bounded_batch_intervals() {
    // Arrange
    let batch_count = 70;

    // Act
    let flushes = (1..=batch_count)
        .filter(|batch| {
            super::verification::storage::should_flush_projection_output_batch(*batch, batch_count)
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(flushes, vec![32, 64, 70]);
}

#[test]
fn should_leave_batched_projection_hash_rebuild_unpublished_until_retry_completes() {
    // Arrange
    let path = std::env::temp_dir().join(format!(
        "cassie_projection_batched_hash_rebuild_{}",
        uuid::Uuid::new_v4()
    ));
    let midge = Midge::new_with_data_dir(&path).expect("create Midge");
    midge
        .create_collection(
            "projection_batched_hash_rebuild",
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_string(),
                    data_type: cassie_core::types::DataType::Text,
                    nullable: false,
                }],
            },
        )
        .expect("create projection collection");
    let rows = (0..5_001)
        .map(|index| {
            (
                Some(format!("row-{index:05}")),
                serde_json::json!({"value": format!("value-{index:05}")}),
            )
        })
        .collect();
    midge
        .put_documents("projection_batched_hash_rebuild", rows)
        .expect("seed projection rows");
    set_projection_output_failure_point(Some(ProjectionOutputFailurePoint::AfterRowBatches));

    // Act
    let interrupted = midge.rebuild_projection_hashes("projection_batched_hash_rebuild");
    let unpublished = midge
        .root_hash("projection_batched_hash_rebuild")
        .expect("read interrupted root");
    let retried = midge
        .rebuild_projection_hashes("projection_batched_hash_rebuild")
        .expect("retry projection hash rebuild");

    // Assert
    assert!(interrupted
        .expect_err("rebuild should stop after row batches")
        .to_string()
        .contains("after row batches"));
    assert!(unpublished.is_none());
    assert_eq!(retried.row_count, 5_001);
    assert_eq!(
        midge
            .list_row_hashes("projection_batched_hash_rebuild")
            .expect("list rebuilt row hashes")
            .len(),
        5_001
    );

    drop(midge);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_publish_complete_fresh_projection_output_across_bounded_batches() {
    // Arrange
    let path = std::env::temp_dir().join(format!(
        "cassie_projection_batched_output_{}",
        uuid::Uuid::new_v4()
    ));
    let midge = Midge::new_with_data_dir(&path).expect("create Midge");
    midge
        .create_collection(
            "projection_batched_output",
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_string(),
                    data_type: cassie_core::types::DataType::Text,
                    nullable: false,
                }],
            },
        )
        .expect("create projection output collection");
    let rows = (0..5_001)
        .map(|index| {
            (
                format!("row-{index:05}"),
                serde_json::json!({"value": format!("value-{index:05}")}),
            )
        })
        .collect::<Vec<_>>();

    // Act
    let (report, root) = midge
        .write_fresh_projection_output_rows("projection_batched_output", rows)
        .expect("write batched projection output");
    let first = midge
        .get_document("projection_batched_output", "row-00000")
        .expect("read first output row");
    let last = midge
        .get_document("projection_batched_output", "row-05000")
        .expect("read last output row");

    // Assert
    assert_eq!(report.stats.row_puts, 5_001);
    assert_eq!(report.stats.batch_flushes, 7);
    assert_eq!(root.row_count, 5_001);
    assert_eq!(root.range_count, 20);
    assert_eq!(
        first.expect("first output row").payload["value"],
        "value-00000"
    );
    assert_eq!(
        last.expect("last output row").payload["value"],
        "value-05000"
    );
    assert_eq!(
        midge
            .list_row_hashes("projection_batched_output")
            .expect("list output row hashes")
            .len(),
        5_001
    );

    drop(midge);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_retry_fresh_projection_output_after_a_transient_write_stall() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("create in-memory Midge");
    midge
        .create_collection(
            "projection_output_write_stall",
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_string(),
                    data_type: cassie_core::types::DataType::Text,
                    nullable: false,
                }],
            },
        )
        .expect("create projection output collection");
    let rows = (0..1_001)
        .map(|index| {
            (
                format!("row-{index:04}"),
                serde_json::json!({"value": format!("value-{index:04}")}),
            )
        })
        .collect::<Vec<_>>();
    set_document_write_storage_failures(DocumentWriteStorageFailure::WriteStall, 3);

    // Act
    let result = midge.write_fresh_projection_output_rows("projection_output_write_stall", rows);

    // Assert
    let (report, root) = result.expect("retry the transient projection output write stall");
    let first = midge
        .get_document("projection_output_write_stall", "row-0000")
        .expect("read first output row")
        .expect("first output row");
    let last = midge
        .get_document("projection_output_write_stall", "row-1000")
        .expect("read last output row")
        .expect("last output row");
    assert_eq!(document_write_storage_failures_remaining(), 0);
    assert_eq!(report.stats.row_puts, 1_001);
    assert_eq!(report.stats.batch_flushes, 3);
    assert_eq!(root.row_count, 1_001);
    assert_eq!(first.payload["value"], "value-0000");
    assert_eq!(last.payload["value"], "value-1000");
    assert_eq!(
        midge
            .list_row_hashes("projection_output_write_stall")
            .expect("list output row hashes")
            .len(),
        1_001
    );
}

#[test]
fn should_serialize_projection_hash_repair_with_collection_writes() {
    // Arrange
    let path = std::env::temp_dir().join(format!(
        "cassie_projection_repair_gate_{}",
        uuid::Uuid::new_v4()
    ));
    let midge = Arc::new(Midge::new_with_data_dir(&path).expect("create Midge"));
    midge
        .create_collection(
            "projection_repair_gate",
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_string(),
                    data_type: cassie_core::types::DataType::Text,
                    nullable: true,
                }],
            },
        )
        .expect("create collection");
    midge
        .put_document(
            "projection_repair_gate",
            Some("row-1".to_string()),
            serde_json::json!({"value": "alpha"}),
        )
        .expect("seed document");
    let collection = midge.canonical_collection_name("projection_repair_gate");
    let gate = midge.collection_write_gate(&collection);
    let write_guard = gate.lock();
    let (started_tx, started_rx) = mpsc::channel();
    let (completed_tx, completed_rx) = mpsc::channel();
    let worker_midge = Arc::clone(&midge);

    let worker = thread::spawn(move || {
        started_tx.send(()).expect("signal repair start");
        let result = worker_midge.rebuild_projection_hashes("projection_repair_gate");
        completed_tx.send(result).expect("signal repair finish");
    });
    started_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("repair should start");

    // Act
    let early_result = completed_rx.recv_timeout(Duration::from_millis(100)).ok();
    let blocked_while_write_guard_held = early_result.is_none();
    drop(write_guard);
    let result = early_result.unwrap_or_else(|| {
        completed_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("repair should finish after the write gate is released")
    });
    worker.join().expect("join repair");

    // Assert
    assert!(blocked_while_write_guard_held);
    assert!(result.is_ok());

    drop(midge);
    let _ = std::fs::remove_dir_all(path);
}

fn hash_rebuild_fixture(name: &str, rows: usize) -> (std::path::PathBuf, Midge) {
    let path = std::env::temp_dir().join(format!("cassie_{name}_{}", uuid::Uuid::new_v4()));
    let midge = Midge::new_with_data_dir(&path).expect("create Midge");
    midge
        .create_collection(
            name,
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_string(),
                    data_type: cassie_core::types::DataType::Text,
                    nullable: false,
                }],
            },
        )
        .expect("create projection collection");
    let documents = (0..rows)
        .map(|index| {
            (
                Some(format!("row-{index:05}")),
                serde_json::json!({"value": format!("value-{index:05}")}),
            )
        })
        .collect();
    midge.put_documents(name, documents).expect("seed rows");
    (path, midge)
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_publish_live_hashes_with_buffered_rebuild_commits() {
    // Arrange
    let (path, midge) = hash_rebuild_fixture("projection_hash_rebuild_frontier", 600);

    // Act
    let (root, observed) = crate::adapter::observe_native_commits(|| {
        midge.rebuild_projection_hashes("projection_hash_rebuild_frontier")
    });
    let root = root.expect("rebuild projection hashes");

    // Assert
    assert_eq!(root.row_count, 600);
    assert!(observed.local_buffered_attempts > 0);
    assert_eq!(observed.local_sync_attempts, 0);
    assert_eq!(
        midge
            .root_hash("projection_hash_rebuild_frontier")
            .unwrap()
            .unwrap()
            .digest,
        root.digest
    );
    assert_eq!(
        midge
            .list_row_hashes("projection_hash_rebuild_frontier")
            .unwrap()
            .len(),
        600
    );

    drop(midge);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_recover_published_hashes_after_reopening_the_store() {
    // Arrange
    let (path, midge) = hash_rebuild_fixture("projection_hash_rebuild_reopen", 600);
    let built = midge
        .rebuild_projection_hashes("projection_hash_rebuild_reopen")
        .expect("rebuild projection hashes");
    drop(midge);

    // Act
    let reopened = Midge::new_with_data_dir(&path).expect("reopen Midge");
    let root = reopened
        .root_hash("projection_hash_rebuild_reopen")
        .expect("read recovered root");
    let row_hashes = reopened
        .list_row_hashes("projection_hash_rebuild_reopen")
        .expect("list recovered row hashes")
        .len();

    // Assert
    let summary = |record: &super::RootHashRecord| {
        (
            record.built_generation,
            record.row_count,
            record.range_count,
        )
    };
    assert_eq!(root.as_ref().map(summary), Some(summary(&built)));
    assert_eq!(row_hashes, 600);

    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_keep_interrupted_hash_rebuild_unpublished_across_reopen() {
    // Arrange
    let (path, midge) = hash_rebuild_fixture("projection_hash_rebuild_interrupted", 600);
    set_projection_output_failure_point(Some(ProjectionOutputFailurePoint::AfterRowBatches));
    let interrupted = midge.rebuild_projection_hashes("projection_hash_rebuild_interrupted");
    drop(midge);

    // Act
    let reopened = Midge::new_with_data_dir(&path).expect("reopen Midge");
    let unpublished = reopened
        .root_hash("projection_hash_rebuild_interrupted")
        .expect("read interrupted root");
    let retried = reopened
        .rebuild_projection_hashes("projection_hash_rebuild_interrupted")
        .expect("retry projection hash rebuild");

    // Assert
    assert!(interrupted.is_err());
    assert!(unpublished.is_none());
    assert_eq!(retried.row_count, 600);

    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}

#[path = "verification_tests/debt_retirement.rs"]
mod debt_retirement;
