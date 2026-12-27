use std::cell::RefCell;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use cassie_core::types::{DataType, FieldSchema, Schema};

use super::{CassieError, HashFinish, Midge, COLUMN_BATCH_ARTIFACT, ROLLUP_ARTIFACT};

type Pause = Box<dyn FnOnce()>;

thread_local! {
    static AFTER_DEBT_READ: RefCell<Option<Pause>> = const { RefCell::new(None) };
}

fn rollup_fixture() -> (Midge, String, u64) {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    let collection = midge.canonical_collection_name("rollup_cleanup");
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
    put_row(&midge, &collection, 1);
    let generation = midge
        .collection_generation(&collection)
        .expect("generation");
    (midge, collection, generation)
}

fn write_rollup_debt(midge: &Midge, collection: &str, generation: u64) {
    let mut tx = midge
        .begin_data_rw_tx_for(collection)
        .expect("data transaction");
    Midge::record_rollup_maintenance_debt_in_tx(&mut tx, collection, generation)
        .expect("stage rollup debt");
    tx.commit(midge.write_options_buffered())
        .expect("commit rollup debt");
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_skip_native_commit_only_when_rollup_debt_is_absent() {
    // Arrange
    let (midge, collection, generation) = rollup_fixture();

    // Act
    let (absent, absent_commits) = crate::adapter::observe_native_commits(|| {
        midge.clear_rollup_maintenance_debt_if_present(&collection, generation)
    });
    write_rollup_debt(&midge, &collection, generation);
    let (present, present_commits) = crate::adapter::observe_native_commits(|| {
        midge.clear_rollup_maintenance_debt_if_present(&collection, generation)
    });

    // Assert
    absent.expect("absent debt cleanup");
    present.expect("present debt cleanup");
    assert_eq!(absent_commits.attempted, 0);
    assert_eq!(present_commits.local_buffered_attempts, 1);
    assert!(midge
        .maintenance_debt_for(&collection, ROLLUP_ARTIFACT)
        .unwrap()
        .is_none());
}

#[test]
fn should_preserve_rollup_debt_created_after_an_absence_observation() {
    // Arrange
    let (midge, collection, generation) = rollup_fixture();
    let (paused, after_read) = mpsc::channel();
    let (release, proceed) = mpsc::channel();

    // Act
    let debt = thread::scope(|scope| {
        let worker = scope.spawn(|| {
            AFTER_DEBT_READ.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    paused.send(()).expect("absence observed");
                    proceed
                        .recv_timeout(Duration::from_secs(5))
                        .expect("debt inserted");
                })));
            });
            midge.clear_rollup_maintenance_debt_if_present(&collection, generation)
        });
        after_read
            .recv_timeout(Duration::from_secs(5))
            .expect("cleanup paused");
        write_rollup_debt(&midge, &collection, generation);
        let debt = midge
            .maintenance_debt_for(&collection, ROLLUP_ARTIFACT)
            .unwrap();
        release.send(()).expect("resume cleanup");
        worker
            .join()
            .expect("cleanup worker")
            .expect("cleanup result");
        debt
    });

    // Assert
    assert!(debt.is_some());
    assert_eq!(
        midge
            .maintenance_debt_for(&collection, ROLLUP_ARTIFACT)
            .unwrap(),
        debt
    );
}

#[test]
fn should_preserve_rollup_debt_for_a_newer_generation() {
    // Arrange
    let (midge, collection, old_generation) = rollup_fixture();
    put_row(&midge, &collection, 2);
    let current = midge.collection_generation(&collection).unwrap();
    write_rollup_debt(&midge, &collection, current);

    // Act
    midge
        .clear_rollup_maintenance_debt_if_present(&collection, old_generation)
        .unwrap();
    let debt = midge
        .maintenance_debt_for(&collection, ROLLUP_ARTIFACT)
        .unwrap();

    // Assert
    assert!(current > old_generation);
    assert_eq!(debt.expect("newer debt").target_generation, current);
}

#[test]
fn should_report_buffered_publication_only_for_a_native_commit() {
    // Arrange
    use crate::adapter::documents::{DocumentWriteBatchOptions, DocumentWriteOp};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let (midge, collection, _) = rollup_fixture();
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    let writes = |id: &str| {
        BTreeMap::from([(
            collection.clone(),
            vec![DocumentWriteOp::Put {
                id: id.to_owned(),
                payload: serde_json::json!({"value": 3}),
            }],
        )])
    };

    // Act
    let native = midge
        .apply_document_write_batches_with_options(&writes("native"), &options)
        .unwrap();
    let overlay = Arc::new(parking_lot::Mutex::new(
        crate::adapter::StorageOverlay::default(),
    ));
    let scope = midge
        .enter_transactional_ddl_scope("postgres", overlay, true)
        .unwrap();
    let staged = midge
        .apply_document_write_batches_with_options(&writes("staged"), &options)
        .unwrap();
    drop(scope);

    // Assert
    assert!(native[&collection].native_buffered_commit);
    assert!(!staged[&collection].native_buffered_commit);
}

pub(super) fn pause_after_debt_read() {
    let callback = AFTER_DEBT_READ.with(|slot| slot.borrow_mut().take());
    if let Some(callback) = callback {
        callback();
    }
}

/// Refs #1630.
#[test]
fn should_preserve_opaque_hash_debt_across_a_native_row_write() {
    use crate::adapter::{DocumentWriteBatchOptions, DocumentWriteOp};

    // Arrange
    let (midge, collection, _) = rollup_fixture();
    let relation = midge.row_schema(&collection).unwrap().relation_id;
    let key = Midge::maintenance_debt_key(&collection, super::PROJECTION_HASH_ARTIFACT);
    let opaque = b"invalid hash debt".to_vec();
    let mut tx = midge.begin_data_rw_tx_for(&collection).unwrap();
    tx.put(key.clone(), opaque.clone(), None).unwrap();
    tx.commit(midge.write_options_buffered()).unwrap();
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;

    // Act
    let report = midge
        .apply_document_write_batch_with_options(
            &collection,
            vec![DocumentWriteOp::Put {
                id: "additional".into(),
                payload: serde_json::json!({"value": 2}),
            }],
            &options,
        )
        .unwrap();
    let tx = midge.begin_data_readonly_tx_for(&collection).unwrap();
    let primary_debt = tx.get(&key).unwrap();
    let primary_root = tx.get(&Midge::root_hash_key(&collection)).unwrap();
    drop(tx);
    midge
        .refresh_replayable_sql_maintenance_after_commit(
            &collection,
            report.row_delta,
            &report.changed_ids,
            relation,
        )
        .unwrap();

    // Assert
    assert_eq!(primary_debt.as_deref(), Some(opaque.as_slice()));
    assert!(primary_root.is_none());
    let tx = midge.begin_data_readonly_tx_for(&collection).unwrap();
    assert_eq!(tx.get(&key).unwrap().as_deref(), Some(opaque.as_slice()));
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
    assert!(midge.root_hash(&collection).unwrap().is_none());
    assert_eq!(midge.scan_documents(&collection).unwrap().len(), 2);
}

/// Refs #1630.
#[test]
fn should_consume_the_stale_delta_before_a_new_writer_replaces_its_debt() {
    use crate::adapter::{DocumentWriteBatchOptions, DocumentWriteOp};
    use std::sync::Arc;

    // Arrange
    let (midge, collection, _) = rollup_fixture();
    let midge = Arc::new(midge);
    midge
        .put_documents(
            &collection,
            (1..512)
                .map(|id| (Some(format!("seed-{id}")), serde_json::json!({"value": 1})))
                .collect(),
        )
        .unwrap();
    let relation = midge.row_schema(&collection).unwrap().relation_id;
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    let insert = move |midge: &Midge, table: &str, id: &str| {
        midge
            .apply_document_write_batch_with_options(
                table,
                vec![DocumentWriteOp::Put {
                    id: id.to_owned(),
                    payload: serde_json::json!({"value": 1}),
                }],
                &options,
            )
            .unwrap()
    };
    let first = insert(&midge, &collection, "early");
    let generation = midge.collection_generation(&collection).unwrap();
    let writer = Arc::clone(&midge);
    let table = collection.clone();
    let key = Midge::maintenance_debt_key(&collection, super::PROJECTION_HASH_ARTIFACT);
    AFTER_DEBT_READ.with(|slot| {
        slot.replace(Some(Box::new(move || {
            let tx = writer.begin_data_readonly_tx_for(&table).unwrap();
            let bytes = tx.get(&key).unwrap().unwrap();
            let marker: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(marker["pending_row_delta"], 0);
            drop(tx);
            insert(&writer, &table, "late");
        })));
    });

    // Act
    midge
        .complete_projection_hash_maintenance_inner(
            &collection,
            generation,
            first.row_delta,
            HashFinish::Acknowledged(Some(relation)),
        )
        .unwrap();
    let debt = midge
        .maintenance_debt_for(&collection, super::PROJECTION_HASH_ARTIFACT)
        .unwrap()
        .unwrap();
    let published = midge.projection_metadata(&collection).unwrap().unwrap();
    midge
        .refresh_replayable_sql_maintenance_after_commit(
            &collection,
            1,
            &["late".to_owned()],
            relation,
        )
        .unwrap();

    // Assert
    assert_eq!(published.hashes.root.row_count, 513);
    assert_eq!(debt.target_generation, generation + 1);
    let final_state = midge.projection_metadata(&collection).unwrap().unwrap();
    assert_eq!(final_state.hashes.root.row_count, 514);
    assert!(!midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}

#[test]
fn should_preserve_newer_debt_when_old_maintenance_succeeds_or_fails() {
    // Arrange
    for fail_old_generation in [false, true] {
        let path = std::env::temp_dir().join(format!("cassie-stale-debt-{}", uuid::Uuid::new_v4()));
        let midge = Midge::new_strict_with_data_dir(&path).expect("open local fixture");
        let collection = midge.canonical_collection_name("stale_debt");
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
        put_row(&midge, &collection, 1);
        let old = midge
            .collection_generation(&collection)
            .expect("generation G");

        // Act
        let newer_debt =
            advance_while_debt_writer_is_paused(&midge, &collection, old, fail_old_generation);
        let actual = midge
            .maintenance_debt_for(&collection, COLUMN_BATCH_ARTIFACT)
            .expect("durable debt after prior worker resumes");
        drop(midge);
        let reopened = Midge::new_strict_with_data_dir(&path).expect("reopen local fixture");
        let durable = reopened
            .maintenance_debt_for(&collection, COLUMN_BATCH_ARTIFACT)
            .expect("read durable debt");

        // Assert
        assert_eq!(newer_debt.target_generation, old + 1);
        assert_eq!(newer_debt.retry_count, 1);
        assert_eq!(actual.as_ref(), Some(&newer_debt));
        assert_eq!(durable.as_ref(), Some(&newer_debt));
        reopened
            .retry_maintenance_debt()
            .expect("repair latest generation");
        assert!(reopened
            .maintenance_debt_for(&collection, COLUMN_BATCH_ARTIFACT)
            .expect("debt after repair")
            .is_none());
        assert_eq!(
            reopened
                .get_document(&collection, "row")
                .expect("read authoritative row")
                .expect("row survived reopen")
                .payload,
            serde_json::json!({"value": 2})
        );
        drop(reopened);
        std::fs::remove_dir_all(&path).expect("remove local fixture");
    }
}

fn put_row(midge: &Midge, collection: &str, value: i32) {
    midge
        .put_document(
            collection,
            Some("row".to_owned()),
            serde_json::json!({"value": value}),
        )
        .expect("publish authoritative row");
}

fn advance_while_debt_writer_is_paused(
    midge: &Midge,
    collection: &str,
    old: u64,
    fail_old_generation: bool,
) -> super::MaintenanceDebt {
    let (paused, after_read) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    thread::scope(|scope| {
        let worker = scope.spawn(move || {
            AFTER_DEBT_READ.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    paused.send(()).expect("old generation read");
                    proceed
                        .recv_timeout(Duration::from_secs(5))
                        .expect("generation G+1 committed");
                })));
            });
            if fail_old_generation {
                midge.record_maintenance_failure(
                    collection,
                    COLUMN_BATCH_ARTIFACT,
                    old,
                    &CassieError::Execution("old maintenance failure".to_owned()),
                )
            } else {
                midge.clear_maintenance_debt(collection, COLUMN_BATCH_ARTIFACT, old)
            }
        });
        after_read
            .recv_timeout(Duration::from_secs(5))
            .expect("old debt mutation paused");
        crate::adapter::set_column_batch_maintenance_failure_point(true);
        put_row(midge, collection, 2);
        let saved = midge
            .maintenance_debt_for(collection, COLUMN_BATCH_ARTIFACT)
            .expect("read generation G+1 debt")
            .expect("newer retry recorded");
        release.send(()).expect("resume old generation");
        worker
            .join()
            .expect("old debt worker")
            .expect("stale outcome is harmless");
        saved
    })
}
