use super::StorageOverlay;

#[test]
fn should_publish_nothing_from_an_untouched_overlay() {
    // Arrange
    let overlay = StorageOverlay::default();

    // Act
    let quiet = overlay.publishes_nothing();

    // Assert
    assert!(quiet);
}

#[test]
fn should_publish_a_staged_range_deletion() {
    // Arrange
    let mut overlay = StorageOverlay::default();
    overlay.stage_ranges([(b"a".to_vec(), b"b".to_vec())]);

    // Act
    let quiet = overlay.publishes_nothing();

    // Assert
    assert!(!quiet);
}

#[test]
fn should_publish_a_restarted_sequence_cursor() {
    // Arrange
    let mut overlay = StorageOverlay::default();
    overlay.mark_sequence_restarted(7);

    // Act
    let quiet = overlay.publishes_nothing();

    // Assert
    assert!(!quiet);
}
