use super::StorageOverlay;
use crate::adapter::Midge;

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

#[test]
fn should_advance_the_data_epoch_only_for_a_committed_range_deletion() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    let mut ranges = StorageOverlay::default();
    ranges.stage_ranges([(b"a".to_vec(), b"b".to_vec())]);
    let epoch = || midge.data_epoch().expect("data epoch");
    let before = epoch();

    // Act
    midge
        .commit_storage_overlay("postgres", &StorageOverlay::default())
        .expect("commit nothing");
    let untouched = epoch();
    midge
        .commit_storage_overlay("postgres", &ranges)
        .expect("commit a range deletion");

    // Assert
    assert_eq!((untouched, epoch()), (before, before + 1));
}
