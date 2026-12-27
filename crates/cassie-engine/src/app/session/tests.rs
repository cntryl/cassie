use std::cell::Cell;
use std::sync::Arc;
use std::time::Instant;

use serde_json::json;

use crate::config::CassieRuntimeLimits;
use cassie_runtime::accounted::Accounted;
use cassie_runtime::controls::QueryExecutionControls;

use super::{CassieSession, TransactionRowChange};
use cassie_runtime::CassieError;

#[test]
fn should_reserve_sparse_staged_snapshot_json_before_retaining_owned_changes() {
    // Arrange
    let session = CassieSession::new("postgres".to_owned(), None);
    session.begin_transaction(None).expect("begin transaction");
    let mut payload = serde_json::Value::Null;
    for _ in 0..32 {
        payload = json!({"a": payload});
    }
    session
        .stage_document_write("items", "one".to_owned(), payload)
        .expect("stage sparse JSON");
    let snapshot = session.staged_write_snapshot("items");
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: 16 * 1_024,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let retained_calls = Cell::new(0);

    // Act
    let result = Accounted::try_new(
        &controls,
        snapshot
            .retained_bytes()
            .expect("snapshot retained estimate"),
        || {
            retained_calls.set(retained_calls.get() + 1);
            snapshot.shared_changes()
        },
    );

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(
        retained_calls.get(),
        0,
        "reserve the complete staged snapshot"
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_keep_staged_write_snapshot_immutable_when_session_changes() {
    // Arrange
    let session = CassieSession::new("postgres".to_string(), Some("cassie".to_string()));
    session.begin_transaction(None).expect("begin transaction");
    session
        .stage_document_write(
            "cassie.public.snapshot_items",
            "item-a".to_string(),
            json!({"value": "before"}),
        )
        .expect("stage initial row");
    let snapshot = session.staged_write_snapshot("snapshot_items");
    let shared_changes = snapshot.shared_changes();
    let retained_bytes = snapshot
        .retained_bytes()
        .expect("snapshot retained estimate");

    // Act
    session
        .stage_document_write(
            "cassie.public.snapshot_items",
            "item-b".to_string(),
            json!({"value": "after"}),
        )
        .expect("stage later row");
    session
        .stage_document_delete("cassie.public.snapshot_items", "item-a".to_string())
        .expect("stage later delete");
    let updated = session.staged_write_snapshot("snapshot_items");

    // Assert
    assert!(Arc::ptr_eq(&shared_changes, &snapshot.shared_changes()));
    assert!(retained_bytes > "item-a".len());
    assert!(matches!(
        snapshot.ordered_changes().get("item-a"),
        Some(TransactionRowChange::Upsert(payload))
            if payload == &json!({"value": "before"})
    ));
    assert!(!snapshot.ordered_changes().contains_key("item-b"));
    assert!(matches!(
        updated.ordered_changes().get("item-a"),
        Some(TransactionRowChange::Delete)
    ));
    assert!(updated.ordered_changes().contains_key("item-b"));
    assert!(session.has_collection_changes("snapshot_items"));
}

#[test]
fn should_preserve_cow_snapshots_across_savepoint_rollback() {
    // Arrange
    let session = CassieSession::new("postgres".to_string(), Some("cassie".to_string()));
    session.begin_transaction(None).expect("begin transaction");
    session
        .stage_document_write(
            "snapshot_savepoint_items",
            "item-a".to_string(),
            json!({"value": "kept"}),
        )
        .expect("stage row before savepoint");
    session
        .create_savepoint("before_more")
        .expect("create savepoint");
    let before_more = session.staged_write_snapshot("snapshot_savepoint_items");
    session
        .stage_document_write(
            "snapshot_savepoint_items",
            "item-b".to_string(),
            json!({"value": "rolled back"}),
        )
        .expect("stage row after savepoint");
    let after_more = session.staged_write_snapshot("snapshot_savepoint_items");

    // Act
    session
        .rollback_to_savepoint("before_more")
        .expect("rollback to savepoint");
    let restored = session.staged_write_snapshot("snapshot_savepoint_items");

    // Assert
    assert!(before_more.ordered_changes().contains_key("item-a"));
    assert!(!before_more.ordered_changes().contains_key("item-b"));
    assert!(after_more.ordered_changes().contains_key("item-b"));
    assert_eq!(restored.ordered_changes(), before_more.ordered_changes());
}

#[test]
fn should_report_no_changes_for_an_unmatched_collection_snapshot() {
    // Arrange
    let session = CassieSession::new("postgres".to_string(), Some("cassie".to_string()));
    session.begin_transaction(None).expect("begin transaction");
    session
        .stage_document_write(
            "cassie.public.snapshot_items",
            "item-a".to_string(),
            json!({"value": "present"}),
        )
        .expect("stage row");

    // Act
    let snapshot = session.staged_write_snapshot("other_items");

    // Assert
    assert!(snapshot.is_empty());
    assert!(!session.has_collection_changes("other_items"));
}

#[test]
fn should_reject_a_statement_fork_from_a_retired_transaction() {
    // Arrange
    let session = CassieSession::new("root".into(), None);
    session.begin_transaction(None).expect("old transaction");
    let batch = session.fork_statement_batch().expect("old working fork");
    batch
        .session()
        .stage_document_write("retired_rows", "row".into(), serde_json::json!({"id":1}))
        .expect("old own change");
    session.rollback_transaction();
    session
        .begin_transaction(None)
        .expect("replacement transaction");

    // Act
    let failure = session.publish_statement_batch(&batch);
    let replacement = session.document_change("retired_rows", "row");

    // Assert
    assert!(matches!(failure, Err(CassieError::Execution(_))));
    assert!(replacement.is_none());
    assert_eq!(session.transaction_status(), "in_transaction");
}

#[test]
fn should_hold_old_write_backing_through_savepoint_retirement() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let _scope = crate::midge::adapter::PublicationControlScope::enter(Some(&controls));
    let session = CassieSession::new("postgres".into(), None);
    session.begin_transaction(None).expect("begin");
    session
        .stage_document_write("items", "one".into(), json!({"text": "x".repeat(1024)}))
        .expect("stage original");
    let original = controls.current_query_memory_bytes();
    session.create_savepoint("prior").expect("savepoint");

    // Act
    session
        .stage_document_write("items", "one".into(), json!({"text": "y".repeat(1024)}))
        .expect("stage replacement");
    let overlapping = controls.current_query_memory_bytes();
    session
        .release_savepoint("prior")
        .expect("release savepoint");
    let replacement = controls.current_query_memory_bytes();
    session.rollback_transaction();

    // Assert
    assert!(original >= 1024);
    assert!(overlapping >= original + 1024);
    assert!(replacement >= 1024);
    assert!(replacement < overlapping);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2038.
#[test]
fn should_reserve_a_savepoint_before_installing_it_and_release_its_memory() {
    // Arrange
    let session = CassieSession::new("root".into(), None);
    session.begin_transaction(None).unwrap();
    let controls = |bytes| {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: bytes,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    };
    let restricted = controls(1);
    let admitted = controls(64 * 1_024);

    // Act
    let denied = {
        let _scope = crate::midge::adapter::PublicationControlScope::enter(Some(&restricted));
        session.create_savepoint("s")
    };
    let installed = session.transaction.lock().savepoints.len();
    let _scope = crate::midge::adapter::PublicationControlScope::enter(Some(&admitted));
    session.create_savepoint("outer").unwrap();
    let outer = admitted.current_query_memory_bytes();
    session.create_savepoint("inner").unwrap();
    let nested = admitted.current_query_memory_bytes();
    session.rollback_to_savepoint("outer").unwrap();
    let restored = admitted.current_query_memory_bytes();
    session.release_savepoint("outer").unwrap();

    // Assert
    assert!(matches!(denied, Err(CassieError::ResourceLimit(_))));
    assert_eq!(installed, 0);
    assert_eq!(restricted.current_query_memory_bytes(), 0);
    assert!(outer >= std::mem::size_of::<super::SessionSavepoint>() + "outer".len());
    assert_eq!(nested, outer * 2);
    assert_eq!(restored, outer);
    assert_eq!(admitted.current_query_memory_bytes(), 0);
}
