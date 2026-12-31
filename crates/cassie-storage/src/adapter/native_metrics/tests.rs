#[cfg(feature = "replay-benchmark-observation")]
use super::{observe_native_commits, NativeCommitObservation};
use crate::adapter::Midge;
#[cfg(feature = "replay-benchmark-observation")]
use crate::adapter::StorageFamily;

#[test]
fn should_reject_nonbuffered_adapter_commit_options_before_publication() {
    for options in [
        cntryl_midge::WriteOptions::sync(),
        cntryl_midge::WriteOptions::cloud_strict(),
        cntryl_midge::WriteOptions::best_effort(),
    ] {
        // Arrange
        let midge = Midge::new_in_memory("postgres").unwrap();
        let mut tx = midge.begin_data_rw_tx_for("postgres.public.probe").unwrap();
        tx.put(b"buffered-policy-probe".to_vec(), b"value".to_vec(), None)
            .unwrap();

        // Act
        let result = tx.commit(options);
        let read = midge
            .begin_data_readonly_tx_for("postgres.public.probe")
            .unwrap();

        // Assert
        assert!(result.is_err(), "{options:?}");
        assert!(read.get(b"buffered-policy-probe").unwrap().is_none());
    }
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_attribute_worker_commits_without_interfering_with_nested_native_observer() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    midge.ensure_families_ready().expect("bootstrap families");

    // Act
    let ((result, inner), worker) = super::observe_pgwire_worker(|| {
        observe_native_commits(|| {
            super::observe_pgwire_post_commit(|| {
                midge.raw_put(StorageFamily::Schema, b"observed", b"value")
            })
        })
    });
    let ((), empty) = super::observe_pgwire_worker(|| ());

    // Assert
    result.expect("write committed");
    assert_eq!(inner.attempted, 1);
    assert_eq!(worker.native.attempted, 1);
    assert_eq!(worker.native.succeeded, 1);
    assert_eq!(worker.post_commit_calls, 1);
    assert_eq!(empty.native.attempted, 0);
    assert_eq!(empty.post_commit_calls, 0);
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_restore_nested_post_commit_scope_after_unwind() {
    // Arrange
    let panic = std::panic::catch_unwind(|| {
        super::observe_pgwire_worker(|| {
            super::observe_pgwire_post_commit(|| panic!("injected post-commit panic"));
        })
    });

    // Act
    let ((), worker) = super::observe_pgwire_worker(|| {
        super::observe_pgwire_post_commit(|| super::observe_pgwire_post_commit(|| ()));
    });

    // Assert
    assert!(panic.is_err());
    assert_eq!(worker.post_commit_calls, 1);
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_distinguish_native_commit_result_from_adapter_unknown_outcome() {
    // Arrange
    let before = Midge::new_in_memory("postgres").expect("memory engine");
    before.ensure_families_ready().expect("bootstrap families");
    let after = Midge::new_in_memory("postgres").expect("memory engine");
    after.ensure_families_ready().expect("bootstrap families");

    // Act
    let (before_result, before_worker) = super::observe_pgwire_worker(|| {
        crate::adapter::inject_native_commit_unknown_before_commit();
        before.raw_put(StorageFamily::Schema, b"before", b"value")
    });
    let (after_result, after_worker) = super::observe_pgwire_worker(|| {
        crate::adapter::inject_native_commit_unknown_after_success();
        after.raw_put(StorageFamily::Schema, b"after", b"value")
    });

    // Assert
    assert!(before_result.is_err());
    assert_eq!(before_worker.native.attempted, 0);
    assert!(after_result.is_err());
    assert_eq!(after_worker.native.attempted, 1);
    assert_eq!(after_worker.native.succeeded, 1);
    assert_eq!(after_worker.native.outcome_unknown, 0);
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_count_native_commits_only_within_observation_scope() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    midge
        .raw_put(StorageFamily::Schema, b"before", b"value")
        .unwrap();

    // Act
    let (result, observed) = observe_native_commits(|| {
        midge.raw_put(StorageFamily::Schema, b"inside-1", b"value")?;
        midge.raw_put(StorageFamily::Schema, b"inside-2", b"value")
    });
    midge
        .raw_put(StorageFamily::Schema, b"after", b"value")
        .unwrap();
    let ((), empty) = observe_native_commits(|| ());

    // Assert
    result.unwrap();
    assert_eq!(observed.attempted, 2);
    assert_eq!(observed.succeeded, 2);
    assert_eq!(observed.failed, 0);
    assert_eq!(observed.outcome_unknown, 0);
    assert_eq!(empty, NativeCommitObservation::default());
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_restore_commit_observer_after_unwind() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    midge.ensure_families_ready().expect("bootstrap families");

    // Act
    let panic = std::panic::catch_unwind(|| observe_native_commits(|| panic!("injected panic")));
    let (result, observation) =
        observe_native_commits(|| midge.raw_put(StorageFamily::Schema, b"after-panic", b"value"));

    // Assert
    assert!(panic.is_err());
    result.unwrap();
    assert_eq!(observation.attempted, 1);
    assert_eq!(observation.succeeded, 1);
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_preserve_outer_commit_observer_when_nested_scope_is_rejected() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    midge.ensure_families_ready().expect("bootstrap families");

    // Act
    let (nested, observation) = observe_native_commits(|| {
        let nested = std::panic::catch_unwind(|| observe_native_commits(|| ()));
        midge
            .raw_put(StorageFamily::Schema, b"after-nested", b"value")
            .unwrap();
        nested
    });

    // Assert
    assert!(nested.is_err());
    assert_eq!(observation.attempted, 1);
    assert_eq!(observation.succeeded, 1);
}

#[test]
fn should_forward_engine_durability_counters_without_writes() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    let before = midge.engine.metrics().get_runtime_metrics().unwrap();

    // Act
    let observed = midge.native_durability_metrics().unwrap();
    let after = midge.engine.metrics().get_runtime_metrics().unwrap();

    // Assert
    assert!(observed.wal_fsync_count >= before.wal_fsync_count);
    assert!(observed.wal_fsync_count <= after.wal_fsync_count);
    assert!(observed.wal_accounted_syncs >= before.wal_accounted_syncs);
    assert!(observed.wal_accounted_syncs <= after.wal_accounted_syncs);
    assert!(observed.current_sequence >= before.current_sequence);
    assert!(observed.current_sequence <= after.current_sequence);
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_distinguish_failed_native_commit_outcomes() {
    // Arrange
    use super::observe_native_commit;

    // Act
    let ((), observation) = observe_native_commits(|| {
        let _ = observe_native_commit(cntryl_midge::WriteOptions::sync(), None, || {
            Err(cntryl_midge::MidgeError::Internal("failed".into()))
        });
        let _ = observe_native_commit(cntryl_midge::WriteOptions::sync(), None, || {
            Err(cntryl_midge::MidgeError::OutcomeUnknown("unknown".into()))
        });
    });

    // Assert
    assert_eq!(observation.attempted, 2);
    assert_eq!(observation.succeeded, 0);
    assert_eq!(observation.failed, 1);
    assert_eq!(observation.outcome_unknown, 1);
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_report_native_commit_attempts_by_selected_policy() {
    // Arrange
    use super::observe_native_commit;
    use cntryl_midge::WriteOptions;

    // Act
    let ((), observation) = observe_native_commits(|| {
        for options in [
            WriteOptions::sync(),
            WriteOptions::buffered(),
            WriteOptions::cloud_async(),
            WriteOptions::cloud_strict(),
            WriteOptions::best_effort(),
        ] {
            observe_native_commit(options, None, || Ok(1)).unwrap();
        }
    });

    // Assert
    assert_eq!(observation.first_policy, Some("local_sync"));
    assert_eq!(observation.attempted, 5);
    assert_eq!(observation.succeeded, 5);
    assert_eq!(observation.local_sync_attempts, 1);
    assert_eq!(observation.local_buffered_attempts, 1);
    assert_eq!(observation.cloud_async_attempts, 1);
    assert_eq!(observation.cloud_strict_attempts, 1);
    assert_eq!(observation.best_effort_attempts, 1);
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_attribute_native_commits_to_the_outermost_maintenance_scope() {
    // Arrange
    use super::observe_native_commit;
    use crate::adapter::commit_source::{CommitSource, CommitSourceScope};
    use cntryl_midge::WriteOptions;
    let commit = |options| observe_native_commit(options, None, || Ok(1));

    // Act
    let ((), observation) = observe_native_commits(|| {
        commit(WriteOptions::buffered()).unwrap();
        {
            let _column = CommitSourceScope::enter(CommitSource::ColumnMaintenance);
            commit(WriteOptions::sync()).unwrap();
            let _nested = CommitSourceScope::enter(CommitSource::HashMaintenance);
            commit(WriteOptions::buffered()).unwrap();
        }
        {
            let _hash = CommitSourceScope::enter(CommitSource::HashMaintenance);
            commit(WriteOptions::cloud_strict()).unwrap();
        }
        {
            let _series = CommitSourceScope::enter(CommitSource::TimeSeriesMaintenance);
            commit(WriteOptions::buffered()).unwrap();
        }
        commit(WriteOptions::sync()).unwrap();
    });

    // Assert
    assert_eq!(observation.attempted, 6);
    assert_eq!(observation.primary_attempts, 2);
    assert_eq!(observation.column_maintenance_attempts, 2);
    assert_eq!(observation.hash_maintenance_attempts, 1);
    assert_eq!(observation.time_series_maintenance_attempts, 1);
    assert_eq!(observation.maintenance_barrier_attempts, 2);
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_buffer_every_hash_rebuild_publication() {
    // Arrange
    use cassie_core::types::{DataType, FieldSchema, Schema};
    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    midge
        .create_collection(
            "hash_rebuild_policy",
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_string(),
                    data_type: DataType::Text,
                    nullable: false,
                }],
            },
        )
        .unwrap();
    midge
        .put_documents(
            "hash_rebuild_policy",
            vec![(
                Some("row-1".to_string()),
                serde_json::json!({"value": "one"}),
            )],
        )
        .unwrap();

    // Act
    let (root, observed) =
        observe_native_commits(|| midge.rebuild_projection_hashes("hash_rebuild_policy"));

    // Assert
    assert_eq!(root.unwrap().row_count, 1);
    assert!(observed.local_buffered_attempts >= 3);
    assert_eq!(observed.local_sync_attempts, 0);
    assert_eq!(
        observed.attempted,
        observed.local_buffered_attempts + observed.local_sync_attempts
    );
    assert_eq!(observed.best_effort_attempts, 0);
}

#[test]
fn should_attribute_hash_stage_geometry_only_to_its_native_transaction() {
    // Arrange
    use super::hash_stages::HashCommitStage;

    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    midge.ensure_families_ready().expect("bootstrap families");
    let collection = midge.canonical_collection_name("hash_geometry");

    // Act
    let ((), worker) = super::observe_pgwire_worker(|| {
        let mut staged = midge
            .begin_hash_stage_tx(&collection, HashCommitStage::RowBatch)
            .expect("open tagged transaction");
        staged
            .put(b"tagged".to_vec(), b"value".to_vec(), None)
            .expect("stage put");
        staged.delete(b"old".to_vec()).expect("stage deletion");
        midge
            .raw_put(StorageFamily::Schema, b"unrelated", b"other")
            .expect("commit sibling");
        staged
            .commit(midge.write_options_buffered())
            .expect("commit tagged transaction");
    });

    // Assert
    let stages = serde_json::json!(worker.native_hash_stages);
    assert_eq!(worker.native.attempted, 2);
    assert_eq!(stages["row_batch"]["attempted"], 1);
    assert_eq!(stages["row_batch"]["succeeded"], 1);
    assert_eq!(stages["row_batch"]["staged_operations"], 2);
    assert_eq!(stages["row_batch"]["staged_key_bytes"], 9);
    assert_eq!(stages["row_batch"]["staged_value_bytes"], 5);
    assert_eq!(stages.as_object().expect("stage map").len(), 1);
}

#[test]
fn should_discard_hash_stage_geometry_when_its_transaction_is_dropped() {
    // Arrange
    use super::hash_stages::HashCommitStage;

    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    midge.ensure_families_ready().expect("bootstrap families");
    let collection = midge.canonical_collection_name("dropped_hash_stage");

    // Act
    let ((), worker) = super::observe_pgwire_worker(|| {
        let mut abandoned = midge
            .begin_hash_stage_tx(&collection, HashCommitStage::RowBatch)
            .unwrap();
        abandoned
            .put(b"discard".to_vec(), b"discarded".to_vec(), None)
            .unwrap();
        drop(abandoned);

        midge
            .raw_put(StorageFamily::Schema, b"unrelated", b"other")
            .unwrap();

        let mut published = midge
            .begin_hash_stage_tx(&collection, HashCommitStage::Terminal)
            .unwrap();
        published.put(b"x".to_vec(), b"y".to_vec(), None).unwrap();
        published.commit(midge.write_options_buffered()).unwrap();
    });

    // Assert
    let stages = serde_json::json!(worker.native_hash_stages);
    assert_eq!(worker.native.attempted, 2);
    assert_eq!(stages.as_object().unwrap().len(), 1);
    assert_eq!(stages["terminal"]["staged_operations"], 1);
    assert_eq!(stages["terminal"]["staged_key_bytes"], 1);
    assert_eq!(stages["terminal"]["staged_value_bytes"], 1);
}

#[test]
fn should_distinguish_the_combined_hash_commit_from_legacy_publication() {
    // Arrange
    use cassie_core::types::{DataType, FieldSchema, Schema};

    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    let collection = midge.canonical_collection_name("hash_stage_publication");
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
            Some("one".into()),
            serde_json::json!({"value": 1}),
        )
        .expect("seed previous hashes");
    let relation = midge
        .row_schema(&collection)
        .expect("source schema")
        .relation_id;
    let generation = midge
        .collection_generation(&collection)
        .expect("source generation");

    // Act
    let (legacy_result, legacy) = super::observe_pgwire_worker(|| {
        midge.complete_projection_hash_maintenance(&collection, generation, 0)
    });
    legacy_result.expect("publish through the legacy path");
    let mut debt = midge
        .begin_data_rw_tx_for(&collection)
        .expect("open debt writer");
    // The root stays, as in versions that did not remove it with the marker.
    let (key, marker) =
        Midge::projection_hash_maintenance_debt_write(&debt, &collection, generation)
            .expect("encode owned debt");
    debt.put(key, marker, None).expect("stage owned debt");
    debt.commit(midge.write_options_buffered())
        .expect("publish owned debt");
    let (combined_result, combined) = super::observe_pgwire_worker(|| {
        midge.refresh_replayable_sql_maintenance_after_commit(&collection, 0, &[], relation)
    });
    combined_result.expect("publish through the combined path");

    // Assert
    let legacy_stages = serde_json::json!(legacy.native_hash_stages);
    let combined_stages = serde_json::json!(combined.native_hash_stages);
    assert_eq!(legacy_stages["root_invalidation"]["attempted"], 1);
    assert_eq!(combined_stages["root_invalidation"]["attempted"], 1);
    // The hashes are current already, so neither path stores them again.
    for stage in ["obsolete_delete", "row_batch", "range_batch"] {
        assert!(legacy_stages.get(stage).is_none());
        assert!(combined_stages.get(stage).is_none());
    }
    for stage in ["legacy_root", "legacy_metadata", "debt_clear"] {
        assert_eq!(legacy_stages[stage]["attempted"], 1);
        assert!(combined_stages.get(stage).is_none());
    }
    assert!(legacy_stages.get("terminal").is_none());
    assert_eq!(combined_stages["terminal"]["succeeded"], 1);
    assert_eq!(combined_stages["terminal"]["staged_operations"], 3);
    assert_eq!(legacy.native.hash_maintenance_attempts, 4);
    assert_eq!(combined.native.hash_maintenance_attempts, 2);
}
