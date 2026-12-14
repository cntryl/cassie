//! Snapshot epochs and per-relation change tracking.
use super::{ChangeEpochs, HeapChange};

fn observe(epochs: &ChangeEpochs) -> Option<u64> {
    epochs.observe(|| Ok::<_, ()>(())).expect("open snapshot").1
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
    assert_eq!(epoch, None);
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
