//! Snapshot epochs and per-relation change tracking.
use super::{ChangeEpochs, HeapChange, SnapshotEpoch};

fn snapshot(epochs: &ChangeEpochs) -> Option<SnapshotEpoch> {
    epochs.observe(|| Ok::<_, ()>(())).expect("open snapshot").1
}

fn observe(epochs: &ChangeEpochs) -> Option<u64> {
    snapshot(epochs).and_then(SnapshotEpoch::exact)
}

#[test]
fn should_report_the_published_epoch_to_a_quiet_snapshot() {
    // Arrange
    let epochs = ChangeEpochs::default();
    drop(epochs.begin([HeapChange::Relation(7)]));

    // Act
    let epoch = observe(&epochs);

    // Assert
    assert_eq!(epoch, Some(1));
}

#[test]
fn should_report_no_epoch_while_a_publication_is_in_flight() {
    // Arrange
    let epochs = ChangeEpochs::default();
    let in_flight = epochs.begin([HeapChange::Relation(7)]);

    // Act
    let during = observe(&epochs);
    drop(in_flight);
    let after = observe(&epochs);

    // Assert
    assert_eq!((during, after), (None, Some(1)));
}

#[test]
fn should_report_no_epoch_when_a_publication_starts_during_the_open() {
    // Arrange
    let epochs = ChangeEpochs::default();

    // Act
    let ((), epoch) = epochs
        .observe(|| {
            drop(epochs.begin([HeapChange::Relation(7)]));
            Ok::<_, ()>(())
        })
        .expect("open snapshot");

    // Assert
    assert_eq!(epoch.and_then(SnapshotEpoch::exact), None);
}

#[test]
fn should_place_a_snapshot_opened_during_a_publication_at_the_previous_epoch() {
    // Arrange
    let epochs = ChangeEpochs::default();
    drop(epochs.begin([HeapChange::Relation(7)]));
    let in_flight = epochs.begin([HeapChange::Relation(8)]);

    // Act
    let during = snapshot(&epochs).expect("snapshot epoch").at_least();
    drop(in_flight);

    // Assert
    assert_eq!(during, 1);
    assert!(epochs.unchanged_since(7, during));
    assert!(!epochs.unchanged_since(8, during));
}

#[test]
fn should_name_the_last_change_to_any_listed_relation() {
    // Arrange
    let epochs = ChangeEpochs::default();
    drop(epochs.begin([HeapChange::Relation(7)]));
    drop(epochs.begin([HeapChange::Relation(8)]));
    drop(epochs.begin([HeapChange::Relation(9)]));
    let at = observe(&epochs).expect("epoch");

    // Act
    let versions =
        [&[7][..], &[7, 8], &[8, 9], &[10], &[]].map(|relations| epochs.last_change(relations, at));

    // Assert
    assert_eq!(versions, [Some(1), Some(2), Some(3), Some(0), Some(0)]);
}

#[test]
fn should_name_no_change_that_a_snapshot_may_not_hold() {
    // Arrange
    let epochs = ChangeEpochs::default();
    let before = observe(&epochs).expect("epoch");
    drop(epochs.begin([HeapChange::Relation(7)]));

    // Act
    let changed = epochs.last_change(&[7], before);
    let untouched = epochs.last_change(&[8], before);

    // Assert
    assert_eq!((changed, untouched), (None, Some(0)));
}

#[test]
fn should_track_changes_per_relation() {
    // Arrange
    let epochs = ChangeEpochs::default();
    drop(epochs.begin([HeapChange::Relation(7)]));
    let before = observe(&epochs).expect("epoch");
    drop(epochs.begin([HeapChange::Relation(8)]));

    // Act
    let untouched = epochs.unchanged_since(7, before);
    let changed = epochs.unchanged_since(8, before);

    // Assert
    assert_eq!((untouched, changed), (true, false));
}

#[test]
fn should_treat_a_family_change_as_a_change_to_every_relation() {
    // Arrange
    let epochs = ChangeEpochs::default();
    let before = observe(&epochs).expect("epoch");

    // Act
    drop(epochs.begin([HeapChange::Family]));

    // Assert
    assert!(!epochs.unchanged_since(7, before));
}

#[test]
fn should_stop_reporting_epochs_after_a_native_writer() {
    // Arrange
    let epochs = ChangeEpochs::default();
    let before = observe(&epochs).expect("epoch");

    // Act
    epochs.disable();

    // Assert
    assert_eq!(observe(&epochs), None);
    assert!(!epochs.unchanged_since(7, before));
}

#[test]
fn should_order_commits_but_vouch_for_no_rows_with_shared_writers() {
    // Arrange
    let epochs = ChangeEpochs::default();
    epochs.admit_shared_writers();

    // Act
    let read = snapshot(&epochs);
    let write = epochs
        .observe_write(|| Ok::<_, ()>(()))
        .expect("open transaction")
        .1
        .and_then(SnapshotEpoch::exact);
    let first = epochs.begin([HeapChange::Relation(7)]);
    let was_first = epochs.is_first_since(0);
    drop(first);
    let _second = epochs.begin([HeapChange::Relation(7)]);

    // Assert
    assert_eq!((read, write), (None, Some(0)));
    assert!(was_first && !epochs.is_first_since(0));
    assert!(!epochs.unchanged_since(8, 2));
}

#[test]
fn should_order_no_commits_after_a_native_writer() {
    // Arrange
    let epochs = ChangeEpochs::default();
    epochs.disable();

    // Act
    let write = epochs
        .observe_write(|| Ok::<_, ()>(()))
        .expect("open transaction")
        .1;
    let _publication = epochs.begin([HeapChange::Relation(7)]);

    // Assert
    assert_eq!(write, None);
    assert!(!epochs.is_first_since(0));
}
