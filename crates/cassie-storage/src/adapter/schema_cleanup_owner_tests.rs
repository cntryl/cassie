//! A live cleanup walk keeps each captured physical database identity.

use std::sync::mpsc;
use std::time::Duration;

use cassie_core::types::{DataType, Schema};

use crate::adapter::{CassieError, Midge};
use crate::catalog::ViewMeta;

const GUARD: Duration = Duration::from_secs(5);

#[test]
fn should_skip_a_replacement_database_during_a_captured_cleanup_walk() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    midge.create_database("moving", None).unwrap();
    let original = midge.database_family("moving").unwrap();
    let (entered, captured) = mpsc::channel();
    let (release, resumed) = mpsc::channel();
    let _pause = midge.observe_next_live_schema_cleanup_capture_for_test(None, move || {
        entered.send(()).unwrap();
        resumed.recv_timeout(GUARD).unwrap();
    });

    // Act
    let (snapshot, replacement) = std::thread::scope(|scope| {
        let scan = scope.spawn(|| midge.pending_live_schema_cleanups());
        captured.recv_timeout(GUARD).unwrap();
        midge.drop_database("moving").unwrap();
        midge.create_database("moving", None).unwrap();
        let replacement = midge.database_family("moving").unwrap();
        midge
            .defer_drop_view("moving.public.new_marker", 17)
            .unwrap();
        release.send(()).unwrap();
        (scan.join().unwrap().unwrap(), replacement)
    });
    let fresh = midge.pending_schema_cleanups().unwrap();

    // Assert
    assert_ne!(replacement.id(), original.id());
    assert_eq!(snapshot.len(), 0);
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].collection(), "moving.public.new_marker");
}

#[test]
fn should_report_native_open_errors_for_a_still_registered_cleanup_owner() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    midge.create_database("missing_physical", None).unwrap();
    let current = midge.database_family("missing_physical").unwrap();
    // Model a real native missing-family error without touching the logical registry.
    midge.engine.drop_column_family(current.id()).unwrap();

    // Act
    let refused = midge.pending_live_schema_cleanups();

    // Assert
    assert!(matches!(refused,
        Err(CassieError::Native(cntryl_midge::MidgeError::InvalidArgument(message)))
        if message == format!("column family {} does not exist", current.id())
    ));
    assert_eq!(
        midge.database_family("missing_physical").unwrap().id(),
        current.id()
    );
}

#[test]
fn should_preserve_a_replacement_view_when_completing_a_captured_cleanup() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    let database = "moving";
    let view = "moving.public.reused";
    let schema = Schema::from_iter([("id".to_owned(), DataType::Int)]);
    midge.create_database(database, None).unwrap();
    let original = midge.database_family(database).unwrap();
    midge
        .put_view(&ViewMeta::new(view, "SELECT 1 AS id", schema.clone()))
        .unwrap();
    midge.defer_drop_view(view, 17).unwrap();
    let captured = midge.pending_live_schema_cleanups().unwrap();
    let old = captured.first().expect("captured original view marker");

    // Act
    let (replacement, retired_view) = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let stale = midge.pending_schema_cleanups().unwrap();
                midge.complete_pending_schema_cleanup(&stale[0]).unwrap();
                let retired_view = midge.get_view(view).unwrap();
                midge.drop_database(database).unwrap();
                midge.create_database(database, None).unwrap();
                midge
                    .put_view(&ViewMeta::new(view, "SELECT 2 AS id", schema))
                    .unwrap();
                midge.defer_drop_view(view, 23).unwrap();
                (midge.database_family(database).unwrap(), retired_view)
            })
            .join()
            .unwrap()
    });
    midge.complete_live_pending_schema_cleanup(old).unwrap();
    let current = midge.get_view(view).unwrap().expect("replacement view");
    let fresh = midge.pending_schema_cleanups().unwrap();

    // Assert
    assert_eq!(captured.len(), 1);
    assert!(retired_view.is_none());
    assert_ne!(replacement.id(), original.id());
    assert_eq!(current.query, "SELECT 2 AS id");
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].collection(), view);
    assert_eq!(fresh[0].blocked_by_epoch, 23);
}

/// Refs #2071
#[test]
fn should_skip_the_cleanup_scan_in_cloud_storage_after_a_clean_check() {
    // Arrange
    let id = uuid::Uuid::new_v4();
    let cache = std::env::temp_dir().join(format!("cassie-cloud-cleanup-{id}"));
    let midge = Midge::new_cloud_simulated_for_test(&cache, "postgres", false).unwrap();
    let first = midge.schema_cleanup_check_generation();

    // Act
    // The commit count is process-wide, so a commit from a concurrent test can
    // land between a check and its read; an undisturbed attempt must skip.
    let skipped = (0..1_000).any(|_| {
        if let Some(generation) = midge.schema_cleanup_check_generation() {
            midge.record_schema_cleanup_clean(generation);
        }
        midge.schema_cleanup_check_generation().is_none()
    });
    drop(midge);
    std::fs::remove_dir_all(cache).unwrap();

    // Assert
    assert!(first.is_some());
    assert!(skipped);
}

fn two_tables(midge: &Midge, rows: usize) {
    for table in ["dropped", "kept"] {
        let schema = Schema::from_iter([("id".to_owned(), DataType::Int)]);
        midge.create_collection(table, schema).unwrap();
    }
    let documents = (0..rows)
        .map(|id| (Some(id.to_string()), serde_json::json!({ "id": id })))
        .collect();
    midge.put_documents("dropped", documents).unwrap();
}

/// Refs #2037.
#[test]
fn should_commit_to_another_table_while_the_cleanup_of_a_dropped_one_is_paused() {
    // Arrange
    let midge = std::sync::Arc::new(Midge::new_in_memory("postgres").unwrap());
    two_tables(&midge, 10);
    midge.defer_drop_collection("dropped", 1).unwrap();
    let pending = midge.pending_live_schema_cleanups().unwrap();
    let (report, written) = std::sync::mpsc::channel();
    let writer = std::sync::Arc::clone(&midge);
    crate::adapter::schema_ops::cleanup_observation::set(move || {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let row = vec![(Some("1".to_owned()), serde_json::json!({ "id": 1 }))];
            let _ = done.send(writer.put_documents("kept", row).is_ok());
        });
        let committed = finished.recv_timeout(std::time::Duration::from_secs(20));
        report.send(committed).unwrap();
        Ok(())
    });

    // Act
    midge
        .complete_live_pending_schema_cleanup(&pending[0])
        .unwrap();

    // Assert
    assert_eq!(written.recv().unwrap(), Ok(true));
    assert_eq!(midge.pending_schema_cleanups().unwrap().len(), 0);
}

/// Refs #2037.
#[test]
fn should_continue_an_interrupted_cleanup_of_a_dropped_table() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").unwrap();
    two_tables(&midge, 10);
    let row_prefix = {
        let relation = midge.row_schema("dropped").unwrap().relation_id;
        Midge::row_prefix(relation)
    };
    let rows_left = || {
        let page = midge.raw_scan_prefix_page_for_collection("dropped", &row_prefix, 100);
        page.unwrap().len()
    };
    let before = rows_left();
    midge.defer_drop_collection("dropped", 1).unwrap();
    crate::adapter::schema_ops::cleanup_observation::set(|| {
        Err(crate::adapter::CassieError::Execution(
            "interrupted".to_owned(),
        ))
    });
    let pending = midge.pending_live_schema_cleanups().unwrap();
    let interrupted = midge.complete_live_pending_schema_cleanup(&pending[0]);

    // Act
    let again = midge.pending_live_schema_cleanups().unwrap();
    midge
        .complete_live_pending_schema_cleanup(&again[0])
        .unwrap();

    // Assert
    assert_eq!(before, 10);
    assert!(interrupted.is_err());
    assert_eq!(rows_left(), 0);
    assert_eq!(midge.pending_schema_cleanups().unwrap().len(), 0);
}
