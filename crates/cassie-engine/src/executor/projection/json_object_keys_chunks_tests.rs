//! Deferred source-directory lifetime probe for the chunk builder.
use super::*;
use crate::config::CassieRuntimeLimits;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

#[test]
fn should_keep_source_owner_during_last_actual_input_move() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let owner = Arc::new(controls.reserve_query_memory(64).expect("source lease"));
    let weak = Arc::downgrade(&owner);
    let observed = Rc::new(Cell::new(false));
    OBSERVE_SOURCE.with(|slot| *slot.borrow_mut() = Some((weak.clone(), Rc::clone(&observed))));
    let retained = RetainedRows {
        rows: vec![BatchRow::new(Vec::new())],
        source_owner: Some(owner),
    };
    // Act
    let guard = build(retained, &controls).expect("chunk");
    // Assert
    assert!(observed.get());
    assert!(weak.upgrade().is_none());
    drop(guard);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

thread_local! {
    pub(super) static MOVE_CLOCKS: Cell<usize> = const { Cell::new(0) };
}

/// Refs #1864
#[test]
fn should_restart_clock_cadence_at_each_owned_batch_move() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    for (left, right, clocks) in [
        (1, 1, 2),
        (257, 0, 2),
        (128, 129, 2),
        (256, 1, 2),
        (3, 254, 2),
        (257, 1, 3),
    ] {
        let batch = |count: usize| (0..count).map(|_| BatchRow::new(Vec::new())).collect();
        let mut batches = OwnedExpanded::untracked(vec![batch(left), batch(right)]);
        batches.require_accounted_flatten(&controls).unwrap();
        MOVE_CLOCKS.set(0);

        // Act
        let rows = batches.flatten(&controls).unwrap();

        // Assert
        assert_eq!(rows.len(), left + right);
        assert_eq!(MOVE_CLOCKS.take(), clocks);
        drop(rows);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
