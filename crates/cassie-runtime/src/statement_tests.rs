use super::StatementControlState;
use std::sync::Arc;

#[test]
fn should_isolate_captured_reads_from_observed_statement_caches() {
    // Arrange
    let state = StatementControlState::default();

    // Act
    let observed = state.observe_ordered_join();
    let captured = observed.captured_read();

    // Assert
    assert!(Arc::ptr_eq(state.executor(), observed.executor()));
    assert!(Arc::ptr_eq(
        state.typed_predicates(),
        observed.typed_predicates()
    ));
    assert!(!Arc::ptr_eq(observed.executor(), captured.executor()));
    assert!(!Arc::ptr_eq(
        observed.typed_predicates(),
        captured.typed_predicates()
    ));
    assert!(std::ptr::eq(state.work(), captured.work()));
}

/// Refs #1861.
#[test]
fn should_hide_ambiguous_scalar_join_observations() {
    use super::ScalarJoinWork;

    // Arrange
    let regular = StatementControlState::default();
    let multiple = regular.observe_ordered_join();
    let incomplete = regular.observe_ordered_join();
    let completed_then_unmeasured = regular.observe_ordered_join();
    let work = ScalarJoinWork {
        operator: "merge",
        left_rows: 1,
        right_rows: 0,
        matched_rows: 0,
        output_rows: 1,
    };

    // Act
    regular.record_scalar_join(Some(work));
    multiple.record_scalar_join(Some(work));
    let single = multiple.scalar_join_work();
    multiple.captured_read().record_scalar_join(Some(work));
    incomplete.record_scalar_join(None);
    incomplete.record_scalar_join(Some(work));
    completed_then_unmeasured.record_scalar_join(Some(work));
    completed_then_unmeasured
        .captured_read()
        .record_scalar_join(None);

    // Assert
    assert_eq!(single.map(|work| work.output_rows), Some(1));
    assert!(regular.scalar_join_work().is_none());
    assert!(multiple.scalar_join_work().is_none());
    assert!(incomplete.scalar_join_work().is_none());
    assert!(completed_then_unmeasured.scalar_join_work().is_none());
}
