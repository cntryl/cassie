use super::*;
use crate::app::CassieSession;
use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use std::sync::{mpsc, Arc};
use std::time::Instant;

// Count real key copies on this test thread, including copies made beneath
// the registry lock. Cloning a shared pointer does not copy the key.
thread_local! {
    static COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Clone for UniqueTransactionKey {
    fn clone(&self) -> Self {
        COPIES.set(COPIES.get() + 1);
        Self {
            relation: self.relation.clone(),
            constraint: self.constraint.clone(),
            field: self.field.clone(),
            value: self.value.clone(),
        }
    }
}

impl Clone for RowTransactionKey {
    fn clone(&self) -> Self {
        COPIES.set(COPIES.get() + 1);
        Self {
            collection: self.collection.clone(),
            id: self.id.clone(),
        }
    }
}

fn unique_key() -> UniqueTransactionKey {
    UniqueTransactionKey {
        relation: "db.public.items".to_owned(),
        constraint: "items_label_key".to_owned(),
        field: "label".to_owned(),
        value: "\"shared\"".to_owned(),
    }
}

/// Refs #2038. One live savepoint at a time, as in a projector event loop.
#[test]
fn should_copy_no_claimed_keys_at_the_first_or_thousandth_savepoint() {
    // Arrange
    let waits = Arc::new(TransactionUniqueWaits::default());
    let session = CassieSession::new("root".into(), None);
    session.attach_transaction_unique_waits(Arc::clone(&waits));
    session.begin_transaction(None).unwrap();
    let owner = session.transaction_unique_owner_id();
    let mut copies = [0; 2];

    // Act
    for event in 1..=1_000 {
        let id = event.to_string();
        let key = UniqueTransactionKey {
            value: id.clone(),
            ..unique_key()
        };
        waits.claim_keys(owner, &BTreeSet::from([key])).unwrap();
        waits.claim_row_without_wait(owner, "items", &id).unwrap();
        COPIES.set(0);
        session.create_savepoint("e").unwrap();
        match event {
            1 => copies[0] = COPIES.get(),
            1_000 => copies[1] = COPIES.get(),
            _ => {}
        }
        session.release_savepoint("e").unwrap();
    }
    let keys = waits.snapshot_owner_keys(owner);
    let rows = waits.snapshot_owner_rows(owner);
    session.rollback_transaction();

    // Assert
    assert_eq!(copies, [0, 0]);
    assert_eq!((keys.len(), rows.len()), (1_000, 1_000));
    assert!(waits.snapshot_owner_keys(owner).is_empty());
    assert!(waits.snapshot_owner_rows(owner).is_empty());
}

/// Refs #2038.
#[test]
fn should_restore_only_the_claims_at_each_live_savepoint_after_key_reuse() {
    // Arrange
    let waits = Arc::new(TransactionUniqueWaits::default());
    let session = CassieSession::new("root".into(), None);
    session.attach_transaction_unique_waits(Arc::clone(&waits));
    session.begin_transaction(None).unwrap();
    let owner = session.transaction_unique_owner_id();
    let claim = |id: &str| {
        let key = UniqueTransactionKey {
            value: id.to_owned(),
            ..unique_key()
        };
        waits.claim_keys(owner, &BTreeSet::from([key])).unwrap();
        waits.claim_row_without_wait(owner, "items", id).unwrap();
    };
    let held = || {
        (
            waits.snapshot_owner_keys(owner),
            waits.snapshot_owner_rows(owner),
        )
    };
    claim("one");
    let original = held();
    session.create_savepoint("e").unwrap();
    claim("two");
    let inner = held();
    session.create_savepoint("e").unwrap();
    claim("one");
    claim("three");

    // Act
    session.rollback_to_savepoint("e").unwrap();
    let first = held();
    claim("three");
    session.release_savepoint("e").unwrap();
    session.rollback_to_savepoint("e").unwrap();
    let second = held();
    claim("two");
    session.rollback_to_savepoint("e").unwrap();
    let repeated = held();
    session.rollback_transaction();

    // Assert
    assert_eq!(first, inner);
    assert_eq!(second, original);
    assert_eq!(repeated, original);
    assert_eq!(held(), (BTreeSet::new(), BTreeSet::new()));
}

/// Refs #2038. A speculative key can be released after a mark has captured it.
#[test]
fn should_keep_a_reacquired_marked_key_and_recheck_a_competing_claim() {
    // Arrange
    let waits = Arc::new(TransactionUniqueWaits::default());
    let session = CassieSession::new("root".into(), None);
    session.attach_transaction_unique_waits(Arc::clone(&waits));
    session.begin_transaction(None).unwrap();
    let owner = session.transaction_unique_owner_id();
    let rival = Uuid::new_v4();
    let keys = BTreeSet::from([unique_key()]);
    waits.claim_keys(owner, &keys).unwrap();
    session.create_savepoint("e").unwrap();

    // Act
    waits.release_keys(owner, &keys);
    let reacquired = waits.claim_keys(owner, &keys).unwrap();
    session.rollback_to_savepoint("e").unwrap();
    let restored = waits.snapshot_owner_keys(owner);
    waits.release_keys(owner, &keys);
    waits.claim_keys(rival, &keys).unwrap();
    let conflict = session.rollback_to_savepoint("e");
    let rival_keys = waits.snapshot_owner_keys(rival);
    waits.release_owner(rival);
    session.rollback_to_savepoint("e").unwrap();
    let recovered = waits.snapshot_owner_keys(owner);
    session.rollback_transaction();

    // Assert
    assert_eq!(reacquired, UniqueKeyClaim::Claimed(keys.clone()));
    assert_eq!(restored, keys);
    assert!(matches!(
        conflict,
        Err(CassieError::Transaction {
            kind: TransactionErrorKind::DeadlockDetected,
            ..
        })
    ));
    assert_eq!(rival_keys, keys);
    assert_eq!(recovered, keys);
}

fn waiting_pair() -> (TransactionUniqueWaits, Uuid, Uuid, UniqueTransactionKey) {
    let waits = TransactionUniqueWaits::default();
    let owner = Uuid::new_v4();
    let waiter = Uuid::new_v4();
    let key = unique_key();
    waits
        .claim_keys(owner, &BTreeSet::from([key.clone()]))
        .expect("owner claims the key");
    let claim = waits
        .claim_keys(waiter, &BTreeSet::from([key.clone()]))
        .expect("waiter requests the held key");
    assert!(matches!(claim, UniqueKeyClaim::Wait { .. }));
    (waits, owner, waiter, key)
}

#[test]
fn should_clear_wait_edge_when_query_is_canceled() {
    // Arrange
    let (waits, owner, waiter, key) = waiting_pair();
    let cancellation = QueryCancellationHandle::new();
    cancellation.cancel();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation,
    );

    // Act
    let wait_id = waits
        .state
        .lock()
        .waits_for
        .get(&waiter)
        .expect("wait edge")
        .id;
    let result = waits.wait_for_key(waiter, owner, &key, wait_id, &controls);

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert!(!waits.state.lock().waits_for.contains_key(&waiter));
}

#[test]
fn should_clear_wait_edge_when_query_deadline_has_elapsed() {
    // Arrange
    let (waits, owner, waiter, key) = waiting_pair();
    let limits = CassieRuntimeLimits {
        query_timeout_ms: 1,
        ..CassieRuntimeLimits::default()
    };
    let elapsed_start = Instant::now()
        .checked_sub(Duration::from_millis(10))
        .expect("subtract a short duration from the current instant");
    let controls = QueryExecutionControls::from_limits(&limits, elapsed_start);

    // Act
    let wait_id = waits
        .state
        .lock()
        .waits_for
        .get(&waiter)
        .expect("wait edge")
        .id;
    let result = waits.wait_for_key(waiter, owner, &key, wait_id, &controls);

    // Assert
    assert!(matches!(result, Err(CassieError::DeadlineExceeded)));
    assert!(!waits.state.lock().waits_for.contains_key(&waiter));
}

#[test]
fn should_not_clear_newer_wait_from_synchronized_obsolete_cleanup() {
    // Arrange
    let waits = Arc::new(TransactionUniqueWaits::default());
    let blocker = Uuid::new_v4();
    let waiter = Uuid::new_v4();
    let key = unique_key();
    waits
        .claim_keys(blocker, &BTreeSet::from([key.clone()]))
        .expect("blocker claims the key");
    let UniqueKeyClaim::Wait {
        wait_id: retired_wait_id,
        ..
    } = waits
        .claim_keys(waiter, &BTreeSet::from([key.clone()]))
        .expect("retired wait claim")
    else {
        panic!("expected the original wait");
    };
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let (waiting_sender, waiting_receiver) = mpsc::channel();
    let worker = {
        let waits = Arc::clone(&waits);
        let key = key.clone();
        std::thread::spawn(move || {
            let _observer = observe_next_unique_transaction_wait_for_test(move || {
                waiting_sender.send(()).expect("replacement observer");
            });
            waits.wait_for_key(waiter, blocker, &key, retired_wait_id, &controls)
        })
    };
    waiting_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("obsolete waiter reaches the condition variable");
    let newer_wait_id = Uuid::new_v4();

    // Act
    {
        let mut state = waits.state.lock();
        assert_eq!(
            state.waits_for.insert(
                waiter,
                WaitEdge {
                    blocker,
                    id: newer_wait_id,
                },
            ),
            Some(WaitEdge {
                blocker,
                id: retired_wait_id,
            })
        );
        cancellation.cancel();
        waits.changed.notify_all();
    }
    let result = worker.join().expect("obsolete cleanup worker");

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(
        waits
            .state
            .lock()
            .waits_for
            .get(&waiter)
            .map(|edge| edge.id),
        Some(newer_wait_id)
    );
}

#[test]
fn should_reject_a_unique_key_wait_cycle() {
    // Arrange
    let waits = TransactionUniqueWaits::default();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let first_key = UniqueTransactionKey {
        value: "\"first\"".to_owned(),
        ..unique_key()
    };
    let second_key = UniqueTransactionKey {
        value: "\"second\"".to_owned(),
        ..unique_key()
    };

    // Act
    let first_claim = waits
        .claim_keys(first, &BTreeSet::from([first_key.clone()]))
        .expect("first key claim");
    let second_claim = waits
        .claim_keys(second, &BTreeSet::from([second_key.clone()]))
        .expect("second key claim");
    let first_wait = waits
        .claim_keys(first, &BTreeSet::from([second_key]))
        .expect("first wait");
    let cycle = waits.claim_keys(second, &BTreeSet::from([first_key]));

    // Assert
    assert!(matches!(first_claim, UniqueKeyClaim::Claimed(_)));
    assert!(matches!(second_claim, UniqueKeyClaim::Claimed(_)));
    assert!(matches!(first_wait, UniqueKeyClaim::Wait { .. }));
    assert!(matches!(
        cycle,
        Err(CassieError::Transaction {
            kind: TransactionErrorKind::DeadlockDetected,
            ..
        })
    ));
}

#[test]
fn should_release_row_owner_for_a_later_transaction() {
    // Arrange
    let waits = TransactionUniqueWaits::default();
    let owner = Uuid::new_v4();
    let waiter = Uuid::new_v4();
    let ids = BTreeSet::from(["row-1".to_owned()]);
    assert_eq!(
        waits
            .claim_row_keys(owner, "items", &ids)
            .expect("row claim"),
        RowKeyClaim::Claimed
    );

    // Act
    waits.release_owner(owner);
    let claim = waits
        .claim_row_keys(waiter, "items", &ids)
        .expect("released row claim");

    // Assert
    assert_eq!(claim, RowKeyClaim::Claimed);
}

#[test]
fn should_cancel_a_row_wait_without_retaining_wait_edge() {
    // Arrange
    let waits = TransactionUniqueWaits::default();
    let owner = Uuid::new_v4();
    let waiter = Uuid::new_v4();
    let ids = BTreeSet::from(["row-1".to_owned()]);
    waits
        .claim_row_keys(owner, "items", &ids)
        .expect("row claim");
    let claim = waits
        .claim_row_keys(waiter, "items", &ids)
        .expect("row wait");
    let RowKeyClaim::Wait {
        collection,
        id,
        owner: blocker,
        wait_id,
    } = claim
    else {
        panic!("expected row wait");
    };
    let cancellation = QueryCancellationHandle::new();
    cancellation.cancel();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation,
    );

    // Act
    let result = waits.wait_for_row(waiter, blocker, &collection, &id, wait_id, &controls);

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert!(!waits.state.lock().waits_for.contains_key(&waiter));
}

/// Refs #2073.
#[test]
fn should_name_the_blocking_connection_only_while_the_wait_lasts() {
    use cassie_runtime::backend_wait::{BackendScope, BackendWait};

    // Arrange
    let waits = TransactionUniqueWaits::default();
    let keys = BTreeSet::from([unique_key()]);
    let (owner, waiter) = (Uuid::new_v4(), Uuid::new_v4());
    let claim_as = |process_id: i32, transaction: Uuid| {
        let backend = std::sync::Arc::new(BackendWait::default());
        backend.set_process_id(process_id);
        let _scope = BackendScope::enter(backend);
        waits.claim_keys(transaction, &keys).expect("claim")
    };
    claim_as(1, owner);
    let UniqueKeyClaim::Wait { wait_id, .. } = claim_as(2, waiter) else {
        panic!("the second transaction must wait");
    };

    // Act
    let waiting = waits.blocking_backends(2);
    clear_wait_edge(&mut waits.state.lock(), waiter, owner, wait_id);
    let cleared = waits.blocking_backends(2);
    let kept = waits.state.lock().backends.len();
    waits.release_owner(owner);

    // Assert
    assert_eq!(waiting, [1]);
    assert_eq!(cleared, Vec::<i32>::new());
    assert_eq!(kept, 1);
    assert!(waits.state.lock().backends.is_empty());
}
