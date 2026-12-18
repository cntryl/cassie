use super::StatementControlState;
use std::sync::Arc;

#[test]
fn should_share_caches_with_observer_and_isolate_them_for_captured_reads() {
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
