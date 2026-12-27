//! Advisory locks: named locks that a session or a transaction holds.
//!
//! A lock has no effect on tables. A waiting statement gives up its query worker
//! and its catalog reader, because the holder may need either to finish, for
//! example to create a table while it holds the lock of a migration tool.
//!
//! Waits among advisory locks take part in deadlock detection. A cycle that also
//! contains a wait for a row ends at `lock_timeout` or at the statement deadline.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;
use parking_lot::{Condvar, Mutex};

/// Interval at which a waiting statement re-checks cancellation and deadline.
const WAIT_SLICE: Duration = Duration::from_millis(25);
/// The most different locks that all sessions can hold together.
const MAX_LOCKS: usize = 65_536;

type HolderId = u64;

/// The name of a lock. One `BIGINT` and two `INT` keys are separate spaces.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AdvisoryKey {
    pub(crate) database: String,
    pub(crate) name: AdvisoryName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum AdvisoryName {
    One(i64),
    Two(i32, i32),
    /// The table with this storage id. Only `LOCK TABLE` and writers use it.
    Table(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdvisoryMode {
    Exclusive,
    Shared,
}

/// What ends a hold: an unlock call, or the end of the transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdvisoryScope {
    Session,
    Transaction,
}

/// How often one session took a lock and has not released it.
#[derive(Debug, Default)]
struct Takes {
    session_exclusive: usize,
    session_shared: usize,
    transaction_exclusive: usize,
    transaction_shared: usize,
}

impl Takes {
    const fn count(&mut self, mode: AdvisoryMode, scope: AdvisoryScope) -> &mut usize {
        match (scope, mode) {
            (AdvisoryScope::Session, AdvisoryMode::Exclusive) => &mut self.session_exclusive,
            (AdvisoryScope::Session, AdvisoryMode::Shared) => &mut self.session_shared,
            (AdvisoryScope::Transaction, AdvisoryMode::Exclusive) => {
                &mut self.transaction_exclusive
            }
            (AdvisoryScope::Transaction, AdvisoryMode::Shared) => &mut self.transaction_shared,
        }
    }

    const fn is_exclusive(&self) -> bool {
        self.session_exclusive + self.transaction_exclusive > 0
    }

    const fn is_empty(&self) -> bool {
        !self.is_exclusive() && self.session_shared + self.transaction_shared == 0
    }
}

#[derive(Debug)]
struct Waiter {
    holder: HolderId,
    key: AdvisoryKey,
    mode: AdvisoryMode,
}

#[derive(Debug, Default)]
struct Registry {
    locks: HashMap<AdvisoryKey, BTreeMap<HolderId, Takes>>,
    /// Waiting statements in the order in which they came.
    waiters: BTreeMap<u64, Waiter>,
    next_ticket: u64,
}

impl Registry {
    /// The sessions that keep `holder` from the lock. A request also waits for
    /// earlier waiters that it conflicts with, unless its session already has the
    /// lock, so that new shared locks cannot delay an exclusive one forever.
    fn blockers(
        &self,
        holder: HolderId,
        key: &AdvisoryKey,
        mode: AdvisoryMode,
        ticket: u64,
    ) -> Vec<HolderId> {
        let exclusive = mode == AdvisoryMode::Exclusive;
        let holders = self.locks.get(key);
        let mut blockers = holders
            .into_iter()
            .flatten()
            .filter(|(other, takes)| **other != holder && (exclusive || takes.is_exclusive()))
            .map(|(other, _)| *other)
            .collect::<Vec<_>>();
        if !holders.is_some_and(|holders| holders.contains_key(&holder)) {
            blockers.extend(
                self.waiters
                    .range(..ticket)
                    .map(|(_, waiter)| waiter)
                    .filter(|waiter| {
                        waiter.holder != holder
                            && waiter.key == *key
                            && (exclusive || waiter.mode == AdvisoryMode::Exclusive)
                    })
                    .map(|waiter| waiter.holder),
            );
        }
        blockers
    }

    fn take(
        &mut self,
        holder: HolderId,
        key: &AdvisoryKey,
        mode: AdvisoryMode,
        scope: AdvisoryScope,
    ) -> Result<(), CassieError> {
        if self.locks.len() >= MAX_LOCKS && !self.locks.contains_key(key) {
            return Err(CassieError::ResourceLimit(format!(
                "more than {MAX_LOCKS} advisory locks are held"
            )));
        }
        let takes = self.locks.entry(key.clone()).or_default();
        *takes.entry(holder).or_default().count(mode, scope) += 1;
        Ok(())
    }

    /// Returns whether `holder` had taken the lock this way.
    fn release(
        &mut self,
        holder: HolderId,
        key: &AdvisoryKey,
        mode: AdvisoryMode,
        scope: AdvisoryScope,
    ) -> bool {
        let Some(holders) = self.locks.get_mut(key) else {
            return false;
        };
        let Some(takes) = holders.get_mut(&holder) else {
            return false;
        };
        let count = takes.count(mode, scope);
        if *count == 0 {
            return false;
        }
        *count -= 1;
        if takes.is_empty() {
            holders.remove(&holder);
            if holders.is_empty() {
                self.locks.remove(key);
            }
        }
        true
    }

    /// Whether one of `blockers` waits, directly or through others, for `holder`.
    fn closes_cycle(&self, holder: HolderId, blockers: Vec<HolderId>) -> bool {
        let mut pending = blockers;
        let mut visited = BTreeSet::new();
        while let Some(current) = pending.pop() {
            if current == holder {
                return true;
            }
            if visited.insert(current) {
                for (ticket, waiter) in &self.waiters {
                    if waiter.holder == current {
                        pending.extend(self.blockers(current, &waiter.key, waiter.mode, *ticket));
                    }
                }
            }
        }
        false
    }
}

/// The advisory locks of one server.
#[derive(Debug, Default)]
pub(crate) struct AdvisoryLocks {
    registry: Mutex<Registry>,
    released: Condvar,
}

impl AdvisoryLocks {
    fn try_take(
        &self,
        holder: HolderId,
        key: &AdvisoryKey,
        mode: AdvisoryMode,
        scope: AdvisoryScope,
    ) -> Result<bool, CassieError> {
        let mut registry = self.registry.lock();
        if !registry.blockers(holder, key, mode, u64::MAX).is_empty() {
            return Ok(false);
        }
        registry.take(holder, key, mode, scope).map(|()| true)
    }

    fn take_after_wait(
        &self,
        holder: HolderId,
        key: &AdvisoryKey,
        mode: AdvisoryMode,
        scope: AdvisoryScope,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let mut registry = self.registry.lock();
        let ticket = registry.next_ticket;
        registry.next_ticket += 1;
        let waiter = Waiter {
            holder,
            key: key.clone(),
            mode,
        };
        registry.waiters.insert(ticket, waiter);
        let outcome = loop {
            let blockers = registry.blockers(holder, key, mode, ticket);
            if blockers.is_empty() {
                break registry.take(holder, key, mode, scope);
            }
            if registry.closes_cycle(holder, blockers) {
                break Err(CassieError::Transaction {
                    kind: TransactionErrorKind::DeadlockDetected,
                    message: "deadlock detected while waiting for a lock".to_owned(),
                });
            }
            if let Err(error) = controls.check_interruption() {
                break Err(error);
            }
            self.released.wait_for(&mut registry, WAIT_SLICE);
        };
        registry.waiters.remove(&ticket);
        drop(registry);
        self.released.notify_all();
        outcome
    }

    fn release(&self, holder: HolderId, taken: &[TakenLock], scope: AdvisoryScope) -> bool {
        let mut registry = self.registry.lock();
        let mut released = false;
        for (key, mode) in taken {
            released |= registry.release(holder, key, *mode, scope);
        }
        drop(registry);
        if released {
            self.released.notify_all();
        }
        released
    }

    /// Releases the locks of `holder`; with `session_only`, its transaction
    /// keeps what it took.
    fn release_holder(&self, holder: HolderId, session_only: bool) {
        self.registry.lock().locks.retain(|_, holders| {
            if let Some(takes) = holders.get_mut(&holder) {
                takes.session_exclusive = 0;
                takes.session_shared = 0;
                if !session_only || takes.is_empty() {
                    holders.remove(&holder);
                }
            }
            !holders.is_empty()
        });
        self.released.notify_all();
    }
}

type TakenLock = (AdvisoryKey, AdvisoryMode);

/// The advisory locks of one session. They end with its last handle.
#[derive(Debug)]
pub(crate) struct SessionAdvisoryLocks {
    holder: HolderId,
    locks: OnceLock<Arc<AdvisoryLocks>>,
    /// What the open transaction took, in order. A savepoint remembers a length.
    transaction: Mutex<Vec<TakenLock>>,
}

impl Default for SessionAdvisoryLocks {
    fn default() -> Self {
        static NEXT_HOLDER: AtomicU64 = AtomicU64::new(0);
        Self {
            holder: NEXT_HOLDER.fetch_add(1, Ordering::Relaxed),
            locks: OnceLock::new(),
            transaction: Mutex::default(),
        }
    }
}

impl Drop for SessionAdvisoryLocks {
    fn drop(&mut self) {
        if let Some(locks) = self.locks.get() {
            locks.release_holder(self.holder, false);
        }
    }
}

impl SessionAdvisoryLocks {
    pub(crate) fn transaction_length(&self) -> usize {
        self.transaction.lock().len()
    }

    /// Releases what the transaction took after the first `length` takes.
    pub(crate) fn truncate_transaction(&self, length: usize) {
        let taken = {
            let mut transaction = self.transaction.lock();
            if transaction.len() <= length {
                return;
            }
            transaction.split_off(length)
        };
        if let Some(locks) = self.locks.get() {
            locks.release(self.holder, &taken, AdvisoryScope::Transaction);
        }
    }

    pub(crate) fn release_session_locks(&self) {
        if let Some(locks) = self.locks.get() {
            locks.release_holder(self.holder, true);
        }
    }

    fn unlock(&self, key: AdvisoryKey, mode: AdvisoryMode) -> bool {
        self.locks
            .get()
            .is_some_and(|locks| locks.release(self.holder, &[(key, mode)], AdvisoryScope::Session))
    }
}

/// Locks that end with one statement, because no transaction is open.
#[derive(Debug, Default)]
pub(crate) struct StatementAdvisoryLocks {
    session: OnceLock<Arc<SessionAdvisoryLocks>>,
    taken: Mutex<Vec<TakenLock>>,
}

impl Drop for StatementAdvisoryLocks {
    fn drop(&mut self) {
        let Some(session) = self.session.get() else {
            return;
        };
        if let Some(locks) = session.locks.get() {
            locks.release(
                session.holder,
                self.taken.get_mut(),
                AdvisoryScope::Transaction,
            );
        }
    }
}

/// One call of a lock function.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AdvisoryRequest {
    pub(crate) name: AdvisoryName,
    pub(crate) mode: AdvisoryMode,
    pub(crate) scope: AdvisoryScope,
}

impl super::CassieSession {
    fn advisory_key(&self, name: AdvisoryName) -> AdvisoryKey {
        AdvisoryKey {
            database: self.current_database().unwrap_or_default().to_lowercase(),
            name,
        }
    }

    /// Takes an advisory lock and returns whether it was free. With `wait`, the
    /// statement waits until it is.
    ///
    /// # Errors
    ///
    /// Returns a deadlock, a lock or statement timeout, or a cancellation.
    pub(crate) fn take_advisory_lock(
        &self,
        request: AdvisoryRequest,
        wait: bool,
    ) -> Result<bool, CassieError> {
        let statement = self.advisory_statement()?;
        let own = &self.advisory_locks;
        let locks = own
            .locks
            .get_or_init(|| Arc::clone(&statement.resources.advisory_locks));
        let AdvisoryRequest { name, mode, scope } = request;
        let key = self.advisory_key(name);
        if !locks.try_take(own.holder, &key, mode, scope)? {
            if !wait {
                return Ok(false);
            }
            let waited = self.wait_for_lock(statement.controls, |controls| {
                let mut taken = false;
                let waited = statement.resources.wait_without(controls, || {
                    locks.take_after_wait(own.holder, &key, mode, scope, controls)?;
                    taken = true;
                    Ok(())
                });
                if waited.is_err() && taken {
                    locks.release(own.holder, &[(key.clone(), mode)], scope);
                }
                waited.map(|_| ())
            });
            waited?;
        }
        if scope == AdvisoryScope::Transaction {
            if statement.in_transaction {
                own.transaction.lock().push((key, mode));
            } else {
                let _ = statement.locks.session.set(Arc::clone(own));
                statement.locks.taken.lock().push((key, mode));
            }
        }
        Ok(true)
    }

    /// Takes the lock of a table until the transaction ends. Without a transaction,
    /// it ends with the value returned.
    ///
    /// # Errors
    ///
    /// Returns a deadlock, a lock or statement timeout, or a cancellation, and
    /// `55P03` when the lock is not free and `wait` is false.
    pub(crate) fn take_table_lock(
        &self,
        resources: &super::publication_intent::StatementResources,
        (table, mode): (u64, AdvisoryMode),
        wait: bool,
        controls: &QueryExecutionControls,
    ) -> Result<StatementAdvisoryLocks, CassieError> {
        let scope = AdvisoryScope::Transaction;
        let statement = StatementAdvisoryLocks::default();
        let own = &self.advisory_locks;
        let taken = (
            AdvisoryKey {
                database: String::new(),
                name: AdvisoryName::Table(table),
            },
            mode,
        );
        let in_transaction = self.is_transaction_active();
        if in_transaction && own.transaction.lock().contains(&taken) {
            return Ok(statement);
        }
        let locks = own
            .locks
            .get_or_init(|| Arc::clone(&resources.advisory_locks));
        if !locks.try_take(own.holder, &taken.0, mode, scope)? {
            if !wait {
                return Err(CassieError::Transaction {
                    kind: TransactionErrorKind::LockNotAvailable,
                    message: "could not obtain lock on relation".to_owned(),
                });
            }
            self.wait_for_lock(controls, |controls| {
                let mut is_taken = false;
                let waited = resources.wait_without(controls, || {
                    locks.take_after_wait(own.holder, &taken.0, mode, scope, controls)?;
                    is_taken = true;
                    Ok(())
                });
                if waited.is_err() && is_taken {
                    locks.release(own.holder, std::slice::from_ref(&taken), scope);
                }
                waited.map(|_| ())
            })?;
        }
        if in_transaction {
            own.transaction.lock().push(taken);
        } else {
            let _ = statement.session.set(Arc::clone(own));
            statement.taken.lock().push(taken);
        }
        Ok(statement)
    }

    /// Releases every session lock. The open transaction keeps its own.
    pub(crate) fn unlock_all_advisory_locks(&self) {
        self.advisory_locks.release_session_locks();
    }

    /// Releases one take of a session lock. Returns whether there was one.
    pub(crate) fn unlock_advisory_lock(&self, name: AdvisoryName, mode: AdvisoryMode) -> bool {
        self.advisory_locks.unlock(self.advisory_key(name), mode)
    }
}

#[cfg(test)]
#[path = "advisory_lock_tests.rs"]
mod tests;
