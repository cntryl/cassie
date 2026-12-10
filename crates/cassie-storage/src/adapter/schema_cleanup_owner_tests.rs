//! A live cleanup walk keeps each captured physical database identity.

use std::sync::mpsc;
use std::time::Duration;

use super::{CassieError, Midge};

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
