use std::mem::size_of;
use std::sync::Arc;

use cntryl_midge::{ConflictPolicy, TransactionMode};

use super::{controls, CassieError, DatabasePublication, Midge, RetainedRowHistory};
use crate::adapter::publication::AdapterCommitError;
use crate::adapter::transactions::AdapterTransaction;
use crate::adapter::{QueryMemoryReservation, TransactionErrorKind};

const FIRST: &str = "postgres";
const PEER: &str = "history_peer";
const SEED: &[u8] = b"peer prior value";
const FIRST_VALUE: &[u8] = b"first committed value";
const PEER_VALUE: &[u8] = b"peer replacement value";
const INSERTED_VALUE: &[u8] = b"peer inserted value";
const CALIBRATION_BUDGET: usize = 16 * 1024;

struct Families {
    midge: Midge,
    first: Arc<DatabasePublication>,
    peer: Arc<DatabasePublication>,
    shared_key: Vec<u8>,
    new_key: Vec<u8>,
}

impl Families {
    fn new(budget: usize) -> Self {
        let midge = Midge::new_in_memory(FIRST).expect("in-memory native storage");
        midge
            .configure_repeatable_history_budget(budget)
            .expect("configure the effective history allowance before admission");
        midge.ensure_families_ready().expect("storage families");
        midge.create_database(PEER, None).expect("second database");
        let (first_id, first) = midge
            .data_epoch_publication(FIRST)
            .expect("first family owner");
        let (peer_id, peer) = midge
            .data_epoch_publication(PEER)
            .expect("peer family owner");
        assert_ne!(first_id, peer_id);

        Self {
            midge,
            first,
            peer,
            shared_key: Midge::row_key(17, "same-key-in-both-families"),
            new_key: Midge::row_key(17, "peer-insert"),
        }
    }

    fn capture(&self, database: &str) -> Arc<RetainedRowHistory> {
        self.midge
            .capture_repeatable_row_history(database, &controls().context())
            .expect("capture the native family's row history")
    }

    fn writer(&self, database: &str, mutations: &[(&[u8], &[u8])]) -> AdapterTransaction {
        let mut writer = self
            .midge
            .begin_raw_database_adapter_tx(database, TransactionMode::ReadWrite)
            .expect("native adapter writer");
        writer.set_conflict_policy(ConflictPolicy::AbortOnWriteConflict);
        for &(key, value) in mutations {
            writer
                .put(key.to_vec(), value.to_vec(), None)
                .expect("stage the locally fitting tracked row");
        }
        writer
    }

    fn commit(&self, writer: AdapterTransaction) -> Result<(), AdapterCommitError> {
        writer.commit(self.midge.write_options_buffered())
    }

    fn seed_peer(&self) {
        self.commit(self.writer(PEER, &[(&self.shared_key, SEED)]))
            .expect("commit the original peer row before capturing");
    }

    fn first_writer(&self) -> AdapterTransaction {
        self.writer(FIRST, &[(&self.shared_key, FIRST_VALUE)])
    }

    fn peer_writer(&self) -> AdapterTransaction {
        self.writer(
            PEER,
            &[
                (&self.shared_key, PEER_VALUE),
                (&self.new_key, INSERTED_VALUE),
            ],
        )
    }

    fn rows(&self, database: &str) -> [Option<Vec<u8>>; 2] {
        let reader = self
            .midge
            .begin_raw_database_adapter_tx(database, TransactionMode::ReadOnly)
            .expect("fresh native reader");
        [&self.shared_key, &self.new_key].map(|key| {
            reader
                .get(key)
                .expect("read exact native row value")
                .map(|value| value.to_vec())
        })
    }

    fn assert_shared_key_conflict(&self, capture: &RetainedRowHistory) {
        assert!(matches!(
            capture.check_keys([self.shared_key.as_slice()], &controls().context()),
            Err(CassieError::Transaction {
                kind: TransactionErrorKind::SerializationFailure,
                ..
            })
        ));
    }
}

struct BothCaptured {
    families: Families,
    first: Arc<RetainedRowHistory>,
    peer: Arc<RetainedRowHistory>,
}

impl BothCaptured {
    fn new(budget: usize) -> Self {
        let families = Families::new(budget);
        families.seed_peer();
        let first = families.capture(FIRST);
        let peer = families.capture(PEER);
        families
            .commit(families.first_writer())
            .expect("first captured family fits");
        Self {
            families,
            first,
            peer,
        }
    }
}

fn used(publication: &DatabasePublication) -> usize {
    publication
        .row_history
        .state
        .lock()
        .admission
        .as_ref()
        .map_or(0, QueryMemoryReservation::tracker_used_bytes)
}

fn peak(publication: &DatabasePublication) -> usize {
    publication
        .row_history
        .state
        .lock()
        .admission
        .as_ref()
        .expect("admitted family header")
        .tracker_peak_bytes()
}

fn exact_joint_commit_allowance() -> usize {
    let calibrated = BothCaptured::new(CALIBRATION_BUDGET);
    let families = &calibrated.families;
    let first_retained = used(&families.first);
    let staged = families.peer_writer();
    let peer_staged = used(&families.peer);
    families
        .commit(staged)
        .expect("measure complete native commit backing");
    let peer_peak = peak(&families.peer);
    assert!(
        peer_peak > peer_staged,
        "commit admits the retained-key directory"
    );
    let exact_joint = first_retained + peer_peak;
    assert!(peak(&families.first).max(peer_peak) < exact_joint - 1);
    exact_joint
}

#[test]
fn should_admit_either_history_family_alone_at_the_joint_refusal_limit() {
    // Arrange
    let budget = exact_joint_commit_allowance() - 1;
    let first = Families::new(budget);
    let left_capture = first.capture(FIRST);
    let peer = Families::new(budget);
    peer.seed_peer();
    let peer_capture = peer.capture(PEER);

    // Act
    let first_result = first.commit(first.first_writer());
    let peer_result = peer.commit(peer.peer_writer());

    // Assert
    first_result.expect("the first family alone fits");
    peer_result.expect("the peer family alone fits");
    assert_eq!(first.rows(FIRST), [Some(FIRST_VALUE.to_vec()), None]);
    assert_eq!(
        peer.rows(PEER),
        [Some(PEER_VALUE.to_vec()), Some(INSERTED_VALUE.to_vec())]
    );
    first.assert_shared_key_conflict(&left_capture);
    peer.assert_shared_key_conflict(&peer_capture);
}

#[test]
fn should_refuse_a_joint_history_allocation_one_byte_below_native_publication() {
    // Arrange
    let exact = exact_joint_commit_allowance();
    let limited = BothCaptured::new(exact - 1);
    let fitting = BothCaptured::new(exact);
    let first_before = used(&limited.families.first);
    let peer_before = used(&limited.families.peer);
    let limited_write = limited.families.peer_writer();
    let fitting_write = fitting.families.peer_writer();

    // Act
    let refused = limited.families.commit(limited_write);
    let confirmed = fitting.families.commit(fitting_write);

    // Assert
    assert!(matches!(
        refused,
        Err(AdapterCommitError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(
        limited.families.rows(FIRST),
        [Some(FIRST_VALUE.to_vec()), None]
    );
    assert_eq!(limited.families.rows(PEER), [Some(SEED.to_vec()), None]);
    assert_eq!(used(&limited.families.first), first_before);
    assert_eq!(used(&limited.families.peer), peer_before);
    limited.families.assert_shared_key_conflict(&limited.first);
    assert!(limited
        .peer
        .check_keys(
            [&limited.families.shared_key, &limited.families.new_key].map(Vec::as_slice),
            &controls().context(),
        )
        .is_ok());
    confirmed.expect("the exact joint allowance admits publication");
    assert_eq!(
        fitting.families.rows(PEER),
        [Some(PEER_VALUE.to_vec()), Some(INSERTED_VALUE.to_vec())]
    );
}

fn retirement_bytes(family: &DatabasePublication) -> usize {
    let state = family.row_history.state.lock();
    let active = state
        .active_memory
        .as_ref()
        .expect("active directory")
        .bytes();
    let entries = state
        .entries_memory
        .as_ref()
        .expect("retained directory")
        .bytes();
    let changed_keys: usize = state
        .entries
        .iter()
        .map(|entry| entry.key.value.capacity())
        .sum();
    let capture = size_of::<RetainedRowHistory>() + 2 * size_of::<usize>();
    capture + active + entries + changed_keys
}

#[test]
fn should_restore_joint_history_capacity_after_snapshot_retirement() {
    // Arrange
    let BothCaptured {
        families,
        first,
        peer,
    } = BothCaptured::new(exact_joint_commit_allowance() - 1);
    let first_before = used(&families.first);
    let peer_before = used(&families.peer);
    let retires = retirement_bytes(&families.first);
    let rejected = families.commit(families.peer_writer());
    assert!(matches!(
        rejected,
        Err(AdapterCommitError::Cassie(CassieError::ResourceLimit(_)))
    ));
    families.assert_shared_key_conflict(&first);
    let staged = families.first_writer();
    let first_with_staged = used(&families.first);
    let staged_bytes = first_with_staged - first_before;
    let before_retirement = families.midge.repeatable_history_memory_status();

    // Act
    drop(first);
    let after_retirement = used(&families.first);
    let peer_after_retirement = used(&families.peer);
    let retired_status = families.midge.repeatable_history_memory_status();
    drop(staged);
    let after_staged = used(&families.first);
    let unstaged_status = families.midge.repeatable_history_memory_status();
    let retried = families.commit(families.peer_writer());

    // Assert
    assert!(staged_bytes > 0);
    assert_eq!(first_with_staged - after_retirement, retires);
    assert_eq!(after_retirement - after_staged, staged_bytes);
    assert_eq!(peer_after_retirement, peer_before);
    assert_eq!(
        before_retirement.aggregate_current_bytes,
        first_with_staged + peer_before
    );
    assert_eq!(
        retired_status.aggregate_current_bytes,
        after_retirement + peer_before
    );
    assert_eq!(
        unstaged_status.aggregate_current_bytes,
        after_staged + peer_before
    );
    assert_eq!(
        unstaged_status.aggregate_peak_bytes,
        before_retirement.aggregate_peak_bytes
    );
    assert!(unstaged_status.aggregate_peak_bytes <= unstaged_status.aggregate_limit_bytes);
    let state = families.first.row_history.state.lock();
    assert_eq!(state.entries.capacity(), 0);
    assert_eq!(state.active.capacity(), 0);
    assert_eq!(
        after_staged,
        state
            .admission
            .as_ref()
            .expect("live first family header")
            .bytes()
    );
    drop(state);
    assert!(Arc::ptr_eq(
        &families.first,
        &families
            .midge
            .data_epoch_publication(FIRST)
            .expect("first family is still live")
            .1
    ));
    assert!(Arc::ptr_eq(
        &families.peer,
        &families
            .midge
            .data_epoch_publication(PEER)
            .expect("peer family is still live")
            .1
    ));
    retried.expect("retired capacity fits the exact retried native mutation");
    assert_eq!(used(&families.first), after_staged);
    assert_eq!(families.rows(FIRST), [Some(FIRST_VALUE.to_vec()), None]);
    assert_eq!(
        families.rows(PEER),
        [Some(PEER_VALUE.to_vec()), Some(INSERTED_VALUE.to_vec())]
    );
    families.assert_shared_key_conflict(&peer);
}
