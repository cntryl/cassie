use std::cell::Cell;

use crate::config::CassieRuntimeLimits;
use crate::runtime::RuntimeState;

#[test]
fn should_classify_a_repeated_statement_once() {
    // Arrange
    let runtime = RuntimeState::new(CassieRuntimeLimits::default()).unwrap();
    let classified = Cell::new(0);
    let classify = || {
        classified.set(classified.get() + 1);
        true
    };

    // Act
    let first = runtime.statement_cacheable(7, "SELECT id FROM t", classify);
    let repeat = runtime.statement_cacheable(7, "SELECT id FROM t", || unreachable!());

    // Assert
    assert!(first);
    assert!(repeat);
    assert_eq!(classified.get(), 1);
}

#[test]
fn should_reclassify_other_text_under_the_same_fingerprint() {
    // Arrange
    let runtime = RuntimeState::new(CassieRuntimeLimits::default()).unwrap();
    runtime.statement_cacheable(0, "SELECT id FROM t", || true);

    // Act
    let other = runtime.statement_cacheable(0, "SELECT current_user", || false);
    let again = runtime.statement_cacheable(0, "SELECT current_user", || unreachable!());

    // Assert
    assert!(!other);
    assert!(!again);
}
