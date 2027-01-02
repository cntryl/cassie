//! Conflicts between commits, and commits Midge cannot check.
use cntryl_midge::{ConflictPolicy, MidgeError};

use super::{ConflictCheck, MAX_CHECKED_BYTES};
use crate::adapter::error::StorageRetryKind;
use crate::adapter::transactions::{ExpectedStorageValue, StorageMutation, StorageOverlay};
use crate::adapter::{AdapterTransaction, CassieError, Midge};

const KEY: &[u8] = b"conflict-check-test";

fn midge() -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    midge
}

fn write(midge: &Midge, value: &[u8]) -> AdapterTransaction {
    let family = midge.database_family("postgres").expect("family");
    let mut transaction = midge.begin_data_rw_tx(family.id()).expect("begin");
    transaction
        .put(KEY.to_vec(), value.to_vec(), None)
        .expect("stage");
    transaction
}

fn commit(midge: &Midge, transaction: AdapterTransaction) -> Result<(), CassieError> {
    transaction
        .commit(midge.write_options_buffered())
        .map_err(CassieError::from)
}

#[test]
fn should_reject_a_write_another_commit_made_first() {
    // Arrange
    let midge = midge();
    let slow = write(&midge, b"slow");
    commit(&midge, write(&midge, b"fast")).expect("first commit");

    // Act
    let error = commit(&midge, slow).expect_err("second commit conflicts");

    // Assert
    assert_eq!(
        error.storage_retry_kind(),
        Some(StorageRetryKind::WriteConflict)
    );
}

#[test]
fn should_commit_when_no_other_commit_finished_since_it_began() {
    // Arrange
    let midge = midge();
    commit(&midge, write(&midge, b"first")).expect("first commit");
    let next = write(&midge, b"second");

    // Act
    let committed = commit(&midge, next);

    // Assert
    assert!(committed.is_ok(), "{committed:?}");
}

fn refused(ordered: bool, bytes: usize) -> MidgeError {
    let mut check = ConflictCheck {
        ordered,
        ..ConflictCheck::default()
    };
    check.follow(ConflictPolicy::AbortOnWriteConflict);
    check.count(0, bytes);
    check.refusal(MidgeError::ResourceLimit(cntryl_midge::ResourceLimit::new(
        cntryl_midge::ResourceLimitReason::Memory,
        "too large".to_owned(),
    )))
}

#[test]
fn should_report_a_commit_too_large_to_check_as_a_conflict() {
    // Arrange
    let ordered = true;

    // Act
    let error = refused(ordered, MAX_CHECKED_BYTES);

    // Assert
    assert!(matches!(error, MidgeError::WriteConflict(_)), "{error}");
}

#[test]
fn should_keep_a_refusal_that_trying_again_cannot_help() {
    // Arrange
    let cases = [(true, 0), (false, MAX_CHECKED_BYTES)];

    // Act
    let errors = cases.map(|(ordered, bytes)| refused(ordered, bytes));

    // Assert
    assert!(errors
        .iter()
        .all(|error| matches!(error, MidgeError::ResourceLimit(_))));
}

#[test]
fn should_not_blame_a_conflict_for_a_refusal_without_a_check() {
    // Arrange
    let midge = midge();
    let family = midge.database_family("postgres").expect("family");
    let publication = midge.publication.family(family.id());
    let mut transaction = midge
        .engine
        .begin_tx(family.id(), cntryl_midge::TransactionMode::ReadWrite)
        .expect("begin");
    let epoch = publication
        .epochs
        .observe_write(|| Ok::<_, ()>(()))
        .expect("place")
        .1;
    let mut check = ConflictCheck::starting_at(epoch);
    check.follow(ConflictPolicy::AbortOnWriteConflict);
    check.count(0, MAX_CHECKED_BYTES);
    let _publication = publication.epochs.begin([]);

    // Act
    let check = check
        .skip_when_first(&mut transaction, Some(&publication.epochs))
        .expect("no expected values");
    let error = check.refusal(MidgeError::ResourceLimit(cntryl_midge::ResourceLimit::new(
        cntryl_midge::ResourceLimitReason::Memory,
        "disk budget".to_owned(),
    )));

    // Assert
    assert!(matches!(error, MidgeError::ResourceLimit(_)), "{error}");
}

#[test]
fn should_commit_more_than_midge_can_check_to_cloud_files() {
    // Arrange
    let cache = std::env::temp_dir().join(format!("cassie-conflicts-{}", uuid::Uuid::new_v4()));
    let midge =
        Midge::new_cloud_simulated_for_test(&cache, "postgres", false).expect("simulated cloud");
    midge.ensure_families_ready().expect("families");
    commit(&midge, write(&midge, b"stored")).expect("first commit");
    let family = midge.database_family("postgres").expect("family");
    midge.engine.flush_cf(&family).expect("move to files");
    let mut large = write(&midge, b"next");
    for part in 0..9_u8 {
        large
            .put(vec![b'z', part], vec![0; MAX_CHECKED_BYTES / 8], None)
            .expect("stage");
    }

    // Act
    let committed = commit(&midge, large);

    // Assert
    assert!(committed.is_ok(), "{committed:?}");
    drop(midge);
    let _ = std::fs::remove_dir_all(cache);
}

/// `count` staged changes of 1 MiB each, and the value each key must have.
fn overlay(count: u8, expected: &ExpectedStorageValue) -> StorageOverlay {
    let mut overlay = StorageOverlay::default();
    for part in 0..count {
        overlay.changes.insert(
            vec![b'z', part],
            StorageMutation {
                value: Some(vec![0; MAX_CHECKED_BYTES / 8]),
                ttl_seconds: None,
                expected: expected.clone(),
            },
        );
    }
    overlay
}

#[test]
fn should_check_the_expected_values_of_more_than_midge_can_check() {
    // Arrange
    let cache = std::env::temp_dir().join(format!("cassie-expected-{}", uuid::Uuid::new_v4()));
    let midge =
        Midge::new_cloud_simulated_for_test(&cache, "postgres", false).expect("simulated cloud");
    midge.ensure_families_ready().expect("families");
    commit(&midge, write(&midge, b"stored")).expect("first commit");
    let family = midge.database_family("postgres").expect("family");
    midge.engine.flush_cf(&family).expect("move to files");
    let absent = overlay(9, &ExpectedStorageValue::Missing);

    // Act
    let first = midge.commit_storage_overlay("postgres", &absent);
    let second = midge.commit_storage_overlay("postgres", &absent);

    // Assert
    assert!(first.is_ok(), "{first:?}");
    assert_eq!(
        second.expect_err("the keys exist now").storage_retry_kind(),
        Some(StorageRetryKind::WriteConflict)
    );
    drop(midge);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn should_reject_an_expected_value_another_commit_replaced() {
    // Arrange
    let midge = midge();
    commit(&midge, write(&midge, b"stored")).expect("first commit");
    let expecting = |value: &[u8]| {
        let family = midge.database_family("postgres").expect("family");
        let mut transaction = midge.begin_data_rw_tx(family.id()).expect("begin");
        transaction
            .assert_expected_value(KEY.to_vec(), &ExpectedStorageValue::Present(value.to_vec()))
            .map(|()| transaction)
            .map_err(CassieError::from)
    };
    let current = expecting(b"stored").expect("the stored value");
    let overtaken = expecting(b"stored").expect("the stored value");

    // Act
    let before = commit(&midge, current);
    commit(&midge, write(&midge, b"stored")).expect("same value again");
    let after = commit(&midge, overtaken);
    let different = expecting(b"other").and_then(|transaction| commit(&midge, transaction));

    // Assert
    assert!(before.is_ok(), "{before:?}");
    for refused in [after, different] {
        assert_eq!(
            refused.expect_err("another value").storage_retry_kind(),
            Some(StorageRetryKind::WriteConflict)
        );
    }
}
