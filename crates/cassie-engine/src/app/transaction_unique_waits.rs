//! Transaction scoped ownership for single column unique keys staged by INSERT or UPDATE.

mod claims;
pub(super) use claims::ClaimMark;
use claims::OwnerClaims;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

#[cfg(test)]
use parking_lot::MutexGuard;
use parking_lot::{Condvar, Mutex};
use uuid::Uuid;

#[cfg(test)]
use std::cell::RefCell;
#[cfg(test)]
use std::sync::mpsc::Sender;
#[cfg(test)]
use std::sync::OnceLock;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;

#[cfg(test)]
static ROW_WAIT_OBSERVER: OnceLock<Mutex<Option<Sender<()>>>> = OnceLock::new();
#[cfg(test)]
static ROW_WAIT_TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static UNIQUE_WAIT_TEST_OBSERVER: RefCell<Option<Box<dyn FnOnce() + Send>>> = const { RefCell::new(None) };
}

#[cfg(test)]
struct UniqueWaitTestObserverGuard;

#[cfg(test)]
fn observe_next_unique_transaction_wait_for_test(
    observer: impl FnOnce() + Send + 'static,
) -> UniqueWaitTestObserverGuard {
    UNIQUE_WAIT_TEST_OBSERVER.with(|slot| {
        assert!(
            slot.borrow().is_none(),
            "unique wait observer already installed"
        );
        *slot.borrow_mut() = Some(Box::new(observer));
    });
    UniqueWaitTestObserverGuard
}

#[cfg(test)]
impl Drop for UniqueWaitTestObserverGuard {
    fn drop(&mut self) {
        UNIQUE_WAIT_TEST_OBSERVER.with(|slot| {
            let _ = slot.borrow_mut().take();
        });
    }
}

#[cfg(test)]
fn signal_unique_wait_test_observer() {
    UNIQUE_WAIT_TEST_OBSERVER.with(|slot| {
        if let Some(observer) = slot.borrow_mut().take() {
            observer();
        }
    });
}

#[cfg(test)]
struct RowWaitObserverGuard {
    _test_lock: MutexGuard<'static, ()>,
}

#[cfg(test)]
pub(crate) fn install_row_wait_observer(sender: Sender<()>) -> impl Drop {
    let test_lock = ROW_WAIT_TEST_LOCK.get_or_init(|| Mutex::new(())).lock();
    *ROW_WAIT_OBSERVER.get_or_init(|| Mutex::new(None)).lock() = Some(sender);
    RowWaitObserverGuard {
        _test_lock: test_lock,
    }
}

#[cfg(test)]
impl Drop for RowWaitObserverGuard {
    fn drop(&mut self) {
        if let Some(observer) = ROW_WAIT_OBSERVER.get() {
            *observer.lock() = None;
        }
    }
}

#[cfg(test)]
fn observe_row_wait() {
    if let Some(observer) = ROW_WAIT_OBSERVER.get() {
        if let Some(sender) = observer.lock().as_ref() {
            let _ = sender.send(());
        }
    }
}

#[cfg_attr(not(test), derive(Clone))]
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct UniqueTransactionKey {
    pub(super) relation: String,
    pub(super) constraint: String,
    pub(super) field: String,
    pub(super) value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UniqueKeyClaim {
    /// The keys that the owner had not claimed before.
    Claimed(BTreeSet<UniqueTransactionKey>),
    Wait {
        key: UniqueTransactionKey,
        owner: Uuid,
        wait_id: Uuid,
    },
}

#[cfg_attr(not(test), derive(Clone))]
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RowTransactionKey {
    collection: String,
    id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RowKeyClaim {
    Claimed,
    Wait {
        collection: String,
        id: String,
        owner: Uuid,
        wait_id: Uuid,
    },
}

impl RowKeyClaim {
    pub(crate) fn into_wait(self) -> Option<(String, String, Uuid, Uuid)> {
        match self {
            Self::Claimed => None,
            Self::Wait {
                collection,
                id,
                owner,
                wait_id,
            } => Some((collection, id, owner, wait_id)),
        }
    }
}

#[derive(Debug, Default)]
struct RegistryState {
    owners: BTreeMap<UniqueTransactionKey, Uuid>,
    row_owners: BTreeMap<RowTransactionKey, Uuid>,
    claims: BTreeMap<Uuid, OwnerClaims>,
    waits_for: BTreeMap<Uuid, WaitEdge>,
    /// The connection of each owner and waiter that has one.
    backends: BTreeMap<Uuid, i32>,
}

impl RegistryState {
    fn note_backend(&mut self, owner: Uuid) {
        if let Some(process_id) = cassie_runtime::backend_wait::current_process_id() {
            self.backends.insert(owner, process_id);
        }
    }

    fn release_additions(&mut self, owner: Uuid, mark: &ClaimMark) -> bool {
        let Some(changes) = self
            .claims
            .get(&owner)
            .and_then(|claims| claims.additions_since(mark))
        else {
            return false;
        };
        for segment in changes {
            for key in &segment.keys {
                self.owners.remove(key);
            }
            for row in &segment.rows {
                self.row_owners.remove(row);
            }
        }
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WaitEdge {
    blocker: Uuid,
    id: Uuid,
}

#[derive(Debug, Default)]
pub(crate) struct TransactionUniqueWaits {
    state: Mutex<RegistryState>,
    changed: Condvar,
}

impl TransactionUniqueWaits {
    pub(crate) fn has_row_owners(&self) -> bool {
        !self.state.lock().row_owners.is_empty()
    }

    /// The connections whose transactions `process_id` waits for.
    pub(crate) fn blocking_backends(&self, process_id: i32) -> Vec<i32> {
        let state = self.state.lock();
        let mut blocking = state
            .waits_for
            .iter()
            .filter(|(waiter, _)| state.backends.get(waiter) == Some(&process_id))
            .filter_map(|(_, edge)| state.backends.get(&edge.blocker).copied())
            .collect::<Vec<_>>();
        blocking.sort_unstable();
        blocking.dedup();
        blocking
    }

    pub(crate) fn waiting_count(&self) -> usize {
        self.state.lock().waits_for.len()
    }

    pub(crate) fn has_other_owner(&self, owner: Uuid, key: &UniqueTransactionKey) -> bool {
        self.state
            .lock()
            .owners
            .get(key)
            .is_some_and(|current| *current != owner)
    }

    pub(crate) fn claim_keys(
        &self,
        owner: Uuid,
        keys: &BTreeSet<UniqueTransactionKey>,
    ) -> Result<UniqueKeyClaim, CassieError> {
        self.claim_keys_with_wait(owner, keys, true)
    }

    pub(crate) fn claim_keys_without_wait(
        &self,
        owner: Uuid,
        keys: &BTreeSet<UniqueTransactionKey>,
    ) -> Result<UniqueKeyClaim, CassieError> {
        self.claim_keys_with_wait(owner, keys, false)
    }

    fn claim_keys_with_wait(
        &self,
        owner: Uuid,
        keys: &BTreeSet<UniqueTransactionKey>,
        wait: bool,
    ) -> Result<UniqueKeyClaim, CassieError> {
        let mut state = self.state.lock();
        state.waits_for.remove(&owner);
        if let Some((key, blocker)) = keys.iter().find_map(|key| {
            state
                .owners
                .get(key)
                .filter(|blocker| **blocker != owner)
                .map(|blocker| (key.clone(), *blocker))
        }) {
            if !wait {
                return Err(CassieError::Transaction {
                    kind: TransactionErrorKind::SerializationFailure,
                    message:
                        "unique key is owned by another active transaction; retry the transaction"
                            .to_owned(),
                });
            }
            if closes_wait_cycle(&state, owner, blocker) {
                return Err(deadlock_error());
            }
            let wait_id = Uuid::new_v4();
            state.note_backend(owner);
            state.waits_for.insert(
                owner,
                WaitEdge {
                    blocker,
                    id: wait_id,
                },
            );
            return Ok(UniqueKeyClaim::Wait {
                key,
                owner: blocker,
                wait_id,
            });
        }

        state.note_backend(owner);
        let mut claimed = BTreeSet::new();
        for key in keys {
            if state.owners.insert(key.clone(), owner).is_none() {
                claimed.insert(key.clone());
            }
        }
        if !claimed.is_empty() {
            let tail = &mut state.claims.entry(owner).or_default().tail;
            for key in &claimed {
                tail.claim(key.clone());
            }
        }
        Ok(UniqueKeyClaim::Claimed(claimed))
    }

    /// Gives up keys that `owner` claimed.
    pub(crate) fn release_keys(&self, owner: Uuid, keys: &BTreeSet<UniqueTransactionKey>) {
        if keys.is_empty() {
            return;
        }
        let mut state = self.state.lock();
        let RegistryState { owners, claims, .. } = &mut *state;
        if let Some(claimed) = claims.get_mut(&owner) {
            for key in keys {
                if owners.get(key) == Some(&owner) {
                    let (key, _) = owners.remove_entry(key).expect("owned claim");
                    claimed.tail.release(key);
                }
            }
            if claimed.is_empty() {
                claims.remove(&owner);
            }
        }
        self.changed.notify_all();
    }

    pub(crate) fn wait_for_key(
        &self,
        waiter: Uuid,
        owner: Uuid,
        key: &UniqueTransactionKey,
        wait_id: Uuid,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let mut state = self.state.lock();
        loop {
            if let Err(error) = controls.check_interruption() {
                clear_wait_edge(&mut state, waiter, owner, wait_id);
                return Err(error);
            }
            if state.waits_for.get(&waiter)
                != Some(&WaitEdge {
                    blocker: owner,
                    id: wait_id,
                })
            {
                return Ok(());
            }
            if state.owners.get(key) != Some(&owner) {
                clear_wait_edge(&mut state, waiter, owner, wait_id);
                return Ok(());
            }
            #[cfg(test)]
            signal_unique_wait_test_observer();
            self.changed.wait_for(&mut state, Duration::from_millis(25));
        }
    }

    pub(crate) fn claim_row_keys(
        &self,
        owner: Uuid,
        collection: &str,
        ids: &BTreeSet<String>,
    ) -> Result<RowKeyClaim, CassieError> {
        self.claim_row_set(owner, row_keys(collection, ids).collect())
    }

    /// Claims rows of several tables, all of them or none.
    pub(crate) fn claim_rows_of_tables(
        &self,
        owner: Uuid,
        rows: &BTreeMap<String, BTreeSet<String>>,
    ) -> Result<RowKeyClaim, CassieError> {
        let keys = rows
            .iter()
            .flat_map(|(collection, ids)| row_keys(collection, ids))
            .collect();
        self.claim_row_set(owner, keys)
    }

    fn claim_row_set(
        &self,
        owner: Uuid,
        keys: BTreeSet<RowTransactionKey>,
    ) -> Result<RowKeyClaim, CassieError> {
        let mut state = self.state.lock();
        state.waits_for.remove(&owner);
        if let Some((key, blocker)) = blocked_row(&state, owner, &keys) {
            if closes_wait_cycle(&state, owner, blocker) {
                return Err(deadlock_error());
            }
            let wait_id = Uuid::new_v4();
            state.note_backend(owner);
            state.waits_for.insert(
                owner,
                WaitEdge {
                    blocker,
                    id: wait_id,
                },
            );
            return Ok(RowKeyClaim::Wait {
                collection: key.collection,
                id: key.id,
                owner: blocker,
                wait_id,
            });
        }
        take_rows(&mut state, owner, keys);
        Ok(RowKeyClaim::Claimed)
    }

    /// Claims the rows, or none of them while another transaction owns one.
    /// Returns whether it claimed them. It never waits and records no wait, so
    /// it may run under the write gates.
    pub(crate) fn try_claim_row_keys(
        &self,
        owner: Uuid,
        collection: &str,
        ids: &BTreeSet<String>,
    ) -> bool {
        let keys = row_keys(collection, ids).collect();
        let mut state = self.state.lock();
        let free = blocked_row(&state, owner, &keys).is_none();
        if free {
            take_rows(&mut state, owner, keys);
        }
        free
    }

    /// Claims row `id` of `collection`, or fails if another transaction owns it.
    pub(crate) fn claim_row_without_wait(
        &self,
        owner: Uuid,
        collection: &str,
        id: &str,
    ) -> Result<(), CassieError> {
        let key = RowTransactionKey {
            collection: collection.to_ascii_lowercase(),
            id: id.to_owned(),
        };
        let mut state = self.state.lock();
        if state
            .row_owners
            .get(&key)
            .is_some_and(|current| *current != owner)
        {
            return Err(CassieError::Transaction {
                kind: TransactionErrorKind::SerializationFailure,
                message: "row is owned by another active transaction; retry the transaction"
                    .to_owned(),
            });
        }
        take_rows(&mut state, owner, BTreeSet::from([key]));
        Ok(())
    }

    pub(crate) fn wait_for_row(
        &self,
        waiter: Uuid,
        owner: Uuid,
        collection: &str,
        id: &str,
        wait_id: Uuid,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        self.wait_for_row_while(waiter, owner, collection, id, wait_id, || {
            controls.check_interruption()
        })
    }

    /// Like [`Self::wait_for_row`], but ends with the first error of `check`.
    pub(crate) fn wait_for_row_while(
        &self,
        waiter: Uuid,
        owner: Uuid,
        collection: &str,
        id: &str,
        wait_id: Uuid,
        check: impl Fn() -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let key = RowTransactionKey {
            collection: collection.to_ascii_lowercase(),
            id: id.to_owned(),
        };
        let mut state = self.state.lock();
        loop {
            check().inspect_err(|_| {
                clear_wait_edge(&mut state, waiter, owner, wait_id);
            })?;
            if state.waits_for.get(&waiter)
                != Some(&WaitEdge {
                    blocker: owner,
                    id: wait_id,
                })
            {
                return Ok(());
            }
            if state.row_owners.get(&key) != Some(&owner) {
                clear_wait_edge(&mut state, waiter, owner, wait_id);
                return Ok(());
            }
            #[cfg(test)]
            observe_row_wait();
            self.changed.wait_for(&mut state, Duration::from_millis(25));
        }
    }

    /// Retire an exact edge when a waiter cannot reach the registry wait.
    pub(crate) fn abandon_row_wait(&self, waiter: Uuid, owner: Uuid, wait_id: Uuid) {
        clear_wait_edge(&mut self.state.lock(), waiter, owner, wait_id);
    }

    pub(super) fn mark_owner_claims(&self, owner: Uuid) -> ClaimMark {
        self.state
            .lock()
            .claims
            .get_mut(&owner)
            .map_or_else(ClaimMark::default, OwnerClaims::mark)
    }

    pub(super) fn compact_owner_claims(&self, owner: Uuid) {
        let mut state = self.state.lock();
        if let Some(claims) = state.claims.get_mut(&owner) {
            claims.compact();
            if claims.is_empty() {
                state.claims.remove(&owner);
            }
        }
    }

    /// Restore both kinds of claim under the same registry lock. A lost claim
    /// must be available again before we release any of the newer ones.
    pub(super) fn restore_owner_claims(
        &self,
        owner: Uuid,
        mark: &ClaimMark,
    ) -> Result<(), CassieError> {
        let mut state = self.state.lock();
        if !state.release_additions(owner, mark) {
            // A speculative release or a retired owner can leave a live
            // savepoint without its claims. Recheck both before publishing.
            let saved = mark.snapshot();
            ensure_available(&state.owners, owner, &saved.keys)?;
            ensure_available(&state.row_owners, owner, &saved.rows)?;
            remove_owner_claims(&mut state, owner);
            for key in saved.keys {
                state.owners.insert(key, owner);
            }
            for row in saved.rows {
                state.row_owners.insert(row, owner);
            }
        }
        let claims = OwnerClaims::at(mark);
        if claims.is_empty() {
            state.claims.remove(&owner);
        } else {
            state.claims.insert(owner, claims);
        }
        state.waits_for.remove(&owner);
        self.changed.notify_all();
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn snapshot_owner_keys(&self, owner: Uuid) -> BTreeSet<UniqueTransactionKey> {
        self.state
            .lock()
            .owners
            .iter()
            .filter(|(_, current)| **current == owner)
            .map(|(key, _)| key.clone())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn snapshot_owner_rows(&self, owner: Uuid) -> BTreeSet<RowTransactionKey> {
        self.state
            .lock()
            .row_owners
            .iter()
            .filter(|(_, current)| **current == owner)
            .map(|(row, _)| row.clone())
            .collect()
    }

    pub(crate) fn release_owner(&self, owner: Uuid) {
        let mut state = self.state.lock();
        release_owner_state(&mut state, owner);
        self.changed.notify_all();
    }
}

#[cfg(test)]
#[path = "transaction_unique_waits_issue_tests.rs"]
mod issue_tests;

fn row_keys<'a>(
    collection: &str,
    ids: &'a BTreeSet<String>,
) -> impl Iterator<Item = RowTransactionKey> + 'a {
    let collection = collection.to_ascii_lowercase();
    ids.iter().map(move |id| RowTransactionKey {
        collection: collection.clone(),
        id: id.clone(),
    })
}

/// The first of `keys` that another transaction owns, and that transaction.
fn blocked_row(
    state: &RegistryState,
    owner: Uuid,
    keys: &BTreeSet<RowTransactionKey>,
) -> Option<(RowTransactionKey, Uuid)> {
    keys.iter().find_map(|key| {
        state
            .row_owners
            .get(key)
            .filter(|blocker| **blocker != owner)
            .map(|blocker| (key.clone(), *blocker))
    })
}

fn take_rows(state: &mut RegistryState, owner: Uuid, keys: BTreeSet<RowTransactionKey>) {
    state.note_backend(owner);
    for key in keys {
        if state.row_owners.insert(key.clone(), owner).is_none() {
            state.claims.entry(owner).or_default().tail.rows.insert(key);
        }
    }
}

fn ensure_available<K: Ord>(
    owners: &BTreeMap<K, Uuid>,
    owner: Uuid,
    keys: &BTreeSet<K>,
) -> Result<(), CassieError> {
    if keys
        .iter()
        .any(|key| owners.get(key).is_some_and(|current| *current != owner))
    {
        return Err(deadlock_error());
    }
    Ok(())
}

fn remove_owner_claims(state: &mut RegistryState, owner: Uuid) {
    if let Some(claims) = state.claims.remove(&owner) {
        for changes in claims.segments() {
            for key in &changes.keys {
                if state.owners.get(key) == Some(&owner) {
                    state.owners.remove(key);
                }
            }
            for row in &changes.rows {
                if state.row_owners.get(row) == Some(&owner) {
                    state.row_owners.remove(row);
                }
            }
        }
    }
}

fn release_owner_state(state: &mut RegistryState, owner: Uuid) {
    remove_owner_claims(state, owner);
    state.waits_for.remove(&owner);
    state.backends.remove(&owner);
}

fn closes_wait_cycle(state: &RegistryState, waiter: Uuid, blocker: Uuid) -> bool {
    let mut current = blocker;
    let mut visited = BTreeSet::new();
    while visited.insert(current) {
        if current == waiter {
            return true;
        }
        let Some(next) = state.waits_for.get(&current).map(|edge| edge.blocker) else {
            return false;
        };
        current = next;
    }
    true
}

fn clear_wait_edge(state: &mut RegistryState, waiter: Uuid, owner: Uuid, wait_id: Uuid) {
    if state.waits_for.get(&waiter)
        == Some(&WaitEdge {
            blocker: owner,
            id: wait_id,
        })
    {
        state.waits_for.remove(&waiter);
        if !state.claims.contains_key(&waiter) {
            state.backends.remove(&waiter);
        }
    }
}

fn deadlock_error() -> CassieError {
    CassieError::Transaction {
        kind: TransactionErrorKind::DeadlockDetected,
        message: "deadlock detected while waiting for a unique key".to_owned(),
    }
}

#[cfg(test)]
#[path = "transaction_unique_waits_tests.rs"]
mod tests;
