//! Database ownership for observed prepared index journals.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use crate::adapter::documents::copy_retry_test_hooks;
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{
    CassieError, DocumentWriteBatchOptions, DocumentWriteRef, FieldSchema, Midge, Schema,
    StorageOverlay, TransactionErrorKind,
};
use crate::catalog::{IndexKind, IndexMeta};
use cassie_core::types::DataType;

type Observer = Box<dyn FnOnce()>;
thread_local! {
    static PREPARED: RefCell<Option<Observer>> = const { RefCell::new(None) };
}
const GUARD: Duration = Duration::from_secs(5);

pub(super) fn after_index_prepared() {
    if let Some(observer) = PREPARED.with(RefCell::take) {
        observer();
    }
}

fn seed_index(midge: &Midge, table: &str) -> IndexMeta {
    midge
        .create_collection(
            table,
            Schema {
                fields: vec![FieldSchema {
                    name: "payload".into(),
                    data_type: DataType::Text,
                    nullable: false,
                }],
            },
        )
        .unwrap();
    midge
        .put_documents(
            table,
            vec![(Some("row".into()), serde_json::json!({"payload": "event"}))],
        )
        .unwrap();
    IndexMeta {
        definition_semantics_version: 0,
        collection: table.into(),
        name: "payload_column_idx".into(),
        field: "payload".into(),
        fields: vec!["payload".into()],
        expressions: vec![],
        include_fields: vec![],
        predicate: None,
        kind: IndexKind::Column,
        unique: false,
        options: BTreeMap::new(),
    }
}

fn fixture() -> Midge {
    let midge = Midge::new_in_memory("postgres").unwrap();
    for name in ["tenant_a", "tenant_b"] {
        midge.create_database(name, None).unwrap();
    }
    midge
}

fn assert_published(midge: &Midge, index: &IndexMeta) {
    assert!(midge
        .get_column_batch_metadata(&index.collection, &index.name)
        .unwrap()
        .is_some());
    assert!(!midge
        .has_persisted_index_publication(&index.collection, &index.name)
        .unwrap());
}

fn assert_same_database_pending(error: CassieError, database: &str) {
    let CassieError::Transaction {
        kind: TransactionErrorKind::LockNotAvailable,
        message,
    } = error
    else {
        panic!("expected a typed pending publication refusal: {error:?}")
    };
    assert!(message.contains(database), "{message}");
    assert!(message.contains("pending index publication"), "{message}");
    assert!(message.contains("retry"), "{message}");
    assert!(message.contains("sorted recovery"), "{message}");
}

/// Refs #1630.
#[test]
fn should_record_column_debt_when_a_write_overlaps_index_publication() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let index = seed_index(&midge, "postgres.public.items");
    let (prepared, arrived) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (attempt, started) = mpsc::channel();

    // Act
    let report = std::thread::scope(|scope| {
        let publisher = scope.spawn(|| {
            PREPARED.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    prepared.send(()).unwrap();
                    released.recv_timeout(GUARD).unwrap();
                })))
            });
            midge.put_index(&index)
        });
        arrived.recv_timeout(GUARD).unwrap();
        let writer = scope.spawn(|| {
            let _observer = copy_retry_test_hooks::observe(move |boundary| {
                if matches!(boundary, copy_retry_test_hooks::Boundary::Attempt) {
                    attempt.send(()).unwrap();
                }
            });
            let payload = serde_json::json!({"payload": "updated"});
            let writes = BTreeMap::from([(
                index.collection.clone(),
                vec![DocumentWriteRef::Put {
                    id: "row",
                    payload: crate::adapter::DocumentPayload::Value(&payload),
                }],
            )]);
            let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
            options.refresh_after_commit = false;
            let request = TestRequest::default();
            midge.apply_borrowed_copy_write_batches(&writes, &options, &request.context())
        });
        started.recv_timeout(GUARD).unwrap();
        release.send(()).unwrap();
        publisher.join().unwrap().unwrap();
        writer.join().unwrap().unwrap()
    });
    let generation = midge.collection_generation(&index.collection).unwrap();
    let debt = midge
        .has_column_batch_maintenance_debt(&index.collection)
        .unwrap();
    midge.retry_maintenance_debt().unwrap();

    // Assert
    assert!(report[&index.collection].native_buffered_commit);
    assert!(debt);
    assert!(!midge
        .has_column_batch_maintenance_debt(&index.collection)
        .unwrap());
    assert_eq!(
        midge
            .get_column_batch_metadata(&index.collection, &index.name)
            .unwrap()
            .unwrap()
            .built_generation,
        generation
    );
}

#[test]
fn should_publish_a_column_index_while_another_database_holds_a_prepared_index() {
    // Arrange
    let midge = fixture();
    // Identical schema, table and index names in different physical families.
    let first = seed_index(&midge, "tenant_a.public.items");
    let second = seed_index(&midge, "tenant_b.public.items");
    let (prepared, arrived) = mpsc::channel();
    let (resume, released) = mpsc::channel();

    // Act
    let (result, foreign_pending_during_create, parked) = std::thread::scope(|scope| {
        let parked = scope.spawn(|| {
            PREPARED.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    prepared.send(()).unwrap();
                    released.recv_timeout(GUARD).unwrap();
                })))
            });
            midge.put_index(&second)
        });
        arrived
            .recv_timeout(GUARD)
            .expect("foreign prepared journal committed");
        let result = midge.put_index(&first);
        let still_pending = midge
            .has_persisted_index_publication(&second.collection, &second.name)
            .unwrap();
        resume.send(()).unwrap();
        (result, still_pending, parked.join().unwrap())
    });

    // Assert
    result.expect("a foreign journal cannot block this database");
    assert!(foreign_pending_during_create);
    parked.expect("original publisher completes after release");
    assert_published(&midge, &first);
    assert_published(&midge, &second);
}

#[test]
fn should_refuse_a_new_column_index_until_its_database_journal_recovers() {
    // Arrange
    let midge = fixture();
    let first = seed_index(&midge, "tenant_a.public.prior");
    let second = seed_index(&midge, "tenant_a.public.later");
    crate::adapter::set_index_publication_failure_point(true);
    assert!(midge.put_index(&first).is_err());
    assert!(midge
        .has_persisted_index_publication(&first.collection, &first.name)
        .unwrap());

    // Act
    let rejected = midge
        .put_index(&second)
        .expect_err("durable same-database pending journal");
    let premature = midge.get_index(&second.collection, &second.name).unwrap();
    midge
        .replay_pending_index_publications()
        .expect("ordered replay recovers the original journal");
    midge.put_index(&second).expect("retry after replay");

    // Assert
    assert_same_database_pending(rejected, "tenant_a");
    assert!(premature.is_none());
    assert_published(&midge, &first);
    assert_published(&midge, &second);
}

#[test]
fn should_refuse_a_new_column_index_while_its_own_overlay_holds_a_journal() {
    // Arrange
    let midge = fixture();
    let first = seed_index(&midge, "tenant_a.public.prior");
    let second = seed_index(&midge, "tenant_a.public.later");
    let overlay = Arc::new(parking_lot::Mutex::new(StorageOverlay::default()));
    let scope = midge
        .enter_transactional_ddl_scope("tenant_a", Arc::clone(&overlay), true)
        .unwrap();
    crate::adapter::set_index_publication_failure_point(true);
    assert!(midge.put_index(&first).is_err());
    assert!(midge
        .has_prepared_index_publication(&first.collection, &first.name)
        .unwrap());
    assert!(!midge
        .has_persisted_index_publication(&first.collection, &first.name)
        .unwrap());

    // Act
    let rejected = midge
        .put_index(&second)
        .expect_err("pending journal in the writing overlay");
    let premature = midge.get_index(&second.collection, &second.name).unwrap();
    drop((scope, overlay));
    midge
        .put_index(&second)
        .expect("independent creation after overlay retirement");

    // Assert
    assert_same_database_pending(rejected, "tenant_a");
    assert!(premature.is_none());
    assert!(midge
        .get_index(&first.collection, &first.name)
        .unwrap()
        .is_none());
    assert_published(&midge, &second);
}
