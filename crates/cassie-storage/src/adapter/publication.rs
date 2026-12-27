//! Cassie publication coordination; Midge remains the direct storage owner.

use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, ReentrantMutex, ReentrantMutexGuard};

use super::{CassieError, Midge, NativeRequestControls, StorageRequestContext};
use cassie_core::request::{Interruption, InterruptionError, RequestCancellation, RequestMemory};

#[path = "publication/change_epochs.rs"]
mod change_epochs;
#[cfg(any(test, feature = "storage-test-hooks"))]
mod confirmation_test_hook;
mod native_access;
mod row_history;
pub(super) use change_epochs::{ChangeEpochs, HeapChange, SnapshotEpoch};
pub use row_history::RetainedRowHistory;
pub(super) use row_history::{MutationKeys, PreparedKey};

const RECOVERY_REQUIRED: &str = "storage recovery required after an earlier unconfirmed write; this operation was not submitted; recover and reconcile before retrying";

/// Effective Cassie reservations for repeatable-read write history across database families.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct RepeatableHistoryMemoryStatus {
    pub per_family_limit_bytes: usize,
    pub aggregate_limit_bytes: usize,
    pub aggregate_current_bytes: usize,
    pub aggregate_peak_bytes: usize,
}

/// Mutation history an adapter may retain before its owner configures a budget.
const DEFAULT_HISTORY_MEMORY_BUDGET_BYTES: usize = 10 * 1024 * 1024;

struct HistoryBudgets {
    per_family: usize,
    aggregate: RequestMemory,
}

impl Default for HistoryBudgets {
    fn default() -> Self {
        Self {
            per_family: DEFAULT_HISTORY_MEMORY_BUDGET_BYTES,
            aggregate: RequestMemory::new(DEFAULT_HISTORY_MEMORY_BUDGET_BYTES),
        }
    }
}

#[derive(Debug)]
pub enum AdapterCommitError {
    Native(cntryl_midge::MidgeError),
    Cassie(CassieError),
    RecoveryRequired,
}

impl From<AdapterCommitError> for CassieError {
    fn from(error: AdapterCommitError) -> Self {
        match error {
            AdapterCommitError::Native(error) => Self::from(error),
            AdapterCommitError::Cassie(error) => error,
            AdapterCommitError::RecoveryRequired => {
                Self::RecoveryRequired(RECOVERY_REQUIRED.to_owned())
            }
        }
    }
}

#[derive(Default)]
pub(super) struct PublicationCoordinator {
    families: Mutex<HashMap<cntryl_midge::ColumnFamilyId, Weak<DatabasePublication>>>,
    recovery_required: Arc<AtomicBool>,
    // While a retired registry entry awaits interrupted physical cleanup,
    // keep its gate alive so late openers cannot obtain a new authority.
    incomplete_retirements: Mutex<Vec<Arc<DatabasePublication>>>,
    native_access: native_access::NativeAccess,
    history_budgets: OnceLock<HistoryBudgets>,
    /// Outlives each family's publication gate, which is recreated on
    /// demand: a fresh tracker would vouch for rows it never saw change.
    epochs: Mutex<HashMap<cntryl_midge::ColumnFamilyId, Arc<ChangeEpochs>>>,
    /// Another process may write this storage, outside every family's
    /// publication order.
    shared_writers: AtomicBool,
}

impl PublicationCoordinator {
    pub(super) fn family(&self, family: cntryl_midge::ColumnFamilyId) -> Arc<DatabasePublication> {
        let mut families = self.families.lock();
        families.retain(|_, gate| gate.strong_count() > 0);
        if let Some(existing) = families.get(&family).and_then(Weak::upgrade) {
            return existing;
        }
        let history = self.history_budgets.get_or_init(HistoryBudgets::default);
        let gate = Arc::new(DatabasePublication {
            mutex: ReentrantMutex::new(()),
            data_epoch_write: ReentrantMutex::new(()),
            recovery_required: Arc::clone(&self.recovery_required),
            retiring: AtomicBool::new(false),
            row_history: row_history::RowHistory::new(history.per_family, &history.aggregate),
            epochs: self.epochs(family),
        });
        families.insert(family, Arc::downgrade(&gate));
        gate
    }

    pub(super) fn open_native<T>(
        &self,
        family: cntryl_midge::ColumnFamilyId,
        mode: cntryl_midge::TransactionMode,
        open: impl FnOnce() -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        if mode == cntryl_midge::TransactionMode::ReadOnly {
            return open();
        }
        let publication = self.family(family);
        let opened = self
            .native_access
            .open_writable(family, &publication.retiring, open)?;
        publication.epochs.disable();
        Ok(opened)
    }

    /// The heap change tracker of `family`, kept for the process lifetime.
    pub(super) fn epochs(&self, family: cntryl_midge::ColumnFamilyId) -> Arc<ChangeEpochs> {
        let mut epochs = self.epochs.lock();
        let tracker = epochs.entry(family).or_insert_with(|| {
            let tracker = ChangeEpochs::default();
            if self.shared_writers.load(Ordering::Acquire) {
                tracker.admit_shared_writers();
            }
            Arc::new(tracker)
        });
        Arc::clone(tracker)
    }

    /// Declares that other processes may write this storage, so no family
    /// can vouch for an unchanged relation.
    pub(super) fn admit_shared_writers(&self) {
        let epochs = self.epochs.lock();
        self.shared_writers.store(true, Ordering::Release);
        for tracker in epochs.values() {
            tracker.admit_shared_writers();
        }
    }

    // The caller holds this family publication gate through logical retirement.
    pub(super) fn begin_database_retirement<'a>(
        &self,
        family: cntryl_midge::ColumnFamilyId,
        publication: &'a Arc<DatabasePublication>,
        database: &str,
    ) -> Result<DatabaseRetirement<'a>, CassieError> {
        self.native_access
            .begin_retirement(family, &publication.retiring, database)?;
        // Retirement drops rows outside any publication, and a recreated
        // family may reuse this id: stop vouching for its relations.
        publication.epochs.disable();
        Ok(DatabaseRetirement {
            publication,
            registry_retired: false,
        })
    }

    pub(super) fn retain_incomplete_retirement(&self, retirement: &DatabaseRetirement<'_>) {
        self.incomplete_retirements
            .lock()
            .push(Arc::clone(retirement.publication));
    }

    pub(super) fn admit_tracked_write<T>(
        &self,
        register: impl FnOnce() -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        self.native_access.tracked(register)
    }

    pub(super) fn configure_history_budget(&self, bytes: usize) -> Result<(), CassieError> {
        self.configure_history_budgets(bytes, bytes)
    }

    fn configure_history_budgets(
        &self,
        per_family: usize,
        aggregate: usize,
    ) -> Result<(), CassieError> {
        // Freeze the limits under the same registry lock used by the first family.
        let families = self.families.lock();
        if !families.is_empty()
            || self.history_budgets.get().is_some_and(|current| {
                current.per_family != per_family || current.aggregate.budget() != aggregate
            })
        {
            return Err(CassieError::Unsupported(
                "row-history budget must be configured before storage admission".to_owned(),
            ));
        }
        self.history_budgets.get_or_init(|| HistoryBudgets {
            per_family,
            aggregate: RequestMemory::new(aggregate),
        });
        Ok(())
    }

    fn history_memory_status(&self) -> RepeatableHistoryMemoryStatus {
        let Some(history) = self.history_budgets.get() else {
            return RepeatableHistoryMemoryStatus {
                per_family_limit_bytes: DEFAULT_HISTORY_MEMORY_BUDGET_BYTES,
                aggregate_limit_bytes: DEFAULT_HISTORY_MEMORY_BUDGET_BYTES,
                aggregate_current_bytes: 0,
                aggregate_peak_bytes: 0,
            };
        };
        let current = history.aggregate.current_bytes();
        RepeatableHistoryMemoryStatus {
            per_family_limit_bytes: history.per_family,
            aggregate_limit_bytes: history.aggregate.budget(),
            aggregate_current_bytes: current,
            aggregate_peak_bytes: history.aggregate.peak_bytes().max(current),
        }
    }

    pub(super) fn ensure_recovered(&self) -> Result<(), CassieError> {
        if self.recovery_required.load(Ordering::Acquire) {
            return Err(CassieError::RecoveryRequired(RECOVERY_REQUIRED.to_owned()));
        }
        Ok(())
    }

    pub(super) fn observe_native<T>(
        &self,
        result: Result<T, cntryl_midge::MidgeError>,
    ) -> Result<T, cntryl_midge::MidgeError> {
        if matches!(&result, Err(cntryl_midge::MidgeError::OutcomeUnknown(_))) {
            self.recovery_required.store(true, Ordering::Release);
        }
        result
    }
}

pub(super) struct DatabaseRetirement<'a> {
    publication: &'a Arc<DatabasePublication>,
    registry_retired: bool,
}

impl DatabaseRetirement<'_> {
    pub(super) fn mark_registry_retired(&mut self) {
        self.registry_retired = true;
    }
}

impl Drop for DatabaseRetirement<'_> {
    fn drop(&mut self) {
        if !self.registry_retired {
            self.publication.retiring.store(false, Ordering::Release);
        }
    }
}

pub(super) struct DatabasePublication {
    mutex: ReentrantMutex<()>,
    data_epoch_write: ReentrantMutex<()>,
    recovery_required: Arc<AtomicBool>,
    retiring: AtomicBool,
    pub(super) row_history: row_history::RowHistory,
    pub(super) epochs: Arc<ChangeEpochs>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PublicationBoundary {
    WaitingForGate,
    RecoveryLatched,
}

#[derive(Clone, Default)]
struct PublicationWaitControls {
    query: Option<NativeRequestControls>,
    rest: Option<RestWaitControls>,
    /// Explicit replay cancellation handles, combined with ambient authority.
    replay: Vec<RequestCancellation>,
}

#[derive(Clone)]
struct RestWaitControls {
    cancellation: RequestCancellation,
    deadline: Instant,
}

impl PublicationWaitControls {
    fn check_interruption(&self) -> Result<(), CassieError> {
        if let Some(controls) = &self.query {
            let query = controls.context();
            let outcome = query.check_interruption();
            // A reported query deadline proves that an earlier REST deadline
            // has also elapsed, even if the HTTP future has not fired yet.
            if matches!(outcome, Err(CassieError::DeadlineExceeded))
                && self.rest.as_ref().is_some_and(|rest| {
                    query
                        .deadline()
                        .is_some_and(|deadline| rest.deadline <= deadline)
                })
            {
                return Err(CassieError::RestDeadlineExceeded);
            }
            outcome?;
        }
        if let Some(controls) = &self.rest {
            Interruption::new(Some(controls.deadline), &controls.cancellation)
                .check()
                .map_err(|error| match error {
                    InterruptionError::Canceled => CassieError::QueryCanceled,
                    InterruptionError::DeadlineExceeded => CassieError::RestDeadlineExceeded,
                })?;
        }
        if self.replay.iter().any(RequestCancellation::is_canceled) {
            return Err(CassieError::QueryCanceled);
        }
        Ok(())
    }

    fn with_interruption(
        mut self,
        interruption: Interruption<'_>,
        memory: &cassie_core::request::RequestMemory,
    ) -> Self {
        self.query
            .get_or_insert_with(|| NativeRequestControls::new(interruption, memory.clone()));
        self
    }
}

impl DatabasePublication {
    fn lock<'a>(
        &self,
        gate: &'a ReentrantMutex<()>,
        controls: Option<&PublicationWaitControls>,
        observer: &mut impl FnMut(PublicationBoundary),
    ) -> Result<ReentrantMutexGuard<'a, ()>, AdapterCommitError> {
        let guard = self.lock_recovery_checked(gate, controls, observer)?;
        self.ensure_not_retiring()?;
        Ok(guard)
    }

    fn lock_recovery_checked<'a>(
        &self,
        gate: &'a ReentrantMutex<()>,
        controls: Option<&PublicationWaitControls>,
        observer: &mut impl FnMut(PublicationBoundary),
    ) -> Result<ReentrantMutexGuard<'a, ()>, AdapterCommitError> {
        #[cfg(feature = "replay-benchmark-observation")]
        let start = super::native_metrics::gate_start();
        let guard = if let Some(controls) = controls {
            loop {
                controls
                    .check_interruption()
                    .map_err(AdapterCommitError::Cassie)?;
                if let Some(guard) = gate.try_lock_for(Duration::from_millis(2)) {
                    break guard;
                }
                observer(PublicationBoundary::WaitingForGate);
            }
        } else {
            gate.lock()
        };
        #[cfg(feature = "replay-benchmark-observation")]
        super::native_metrics::record_gate(start, |gates| {
            if std::ptr::eq(gate, &raw const self.data_epoch_write) {
                &mut gates.data_epoch
            } else {
                &mut gates.publication
            }
        });
        if let Some(controls) = controls {
            controls
                .check_interruption()
                .map_err(AdapterCommitError::Cassie)?;
        }
        if self.recovery_required.load(Ordering::Acquire) {
            return Err(AdapterCommitError::RecoveryRequired);
        }
        Ok(guard)
    }

    fn ensure_not_retiring(&self) -> Result<(), AdapterCommitError> {
        if self.retiring.load(Ordering::Acquire) {
            return Err(AdapterCommitError::Cassie(CassieError::Unsupported(
                "the database family is retiring".to_owned(),
            )));
        }
        Ok(())
    }

    /// Called after collection gates, before opening an epoch-changing native transaction.
    pub(super) fn lock_data_epoch_write(&self) -> Result<ReentrantMutexGuard<'_, ()>, CassieError> {
        let controls = CURRENT_CONTROLS.with(|slot| slot.borrow().clone());
        self.lock(
            &self.data_epoch_write,
            controls.as_ref(),
            &mut observe_publication_boundary,
        )
        .map_err(CassieError::from)
    }

    /// Keeps every other commit of this database out until the guard drops.
    /// Called after collection gates and [`Self::lock_data_epoch_write`].
    pub(super) fn lock_publications(&self) -> Result<ReentrantMutexGuard<'_, ()>, CassieError> {
        let controls = CURRENT_CONTROLS.with(|slot| slot.borrow().clone());
        self.lock(
            &self.mutex,
            controls.as_ref(),
            &mut observe_publication_boundary,
        )
        .map_err(CassieError::from)
    }

    /// Publishes a commit without row writes; `heap_ranges` when it deleted
    /// key ranges, which may hold any relation's rows, and `index_relations`
    /// whose scalar index entries it wrote. The commit still advances the
    /// family's epoch: snapshots at one epoch hold one committed state,
    /// metadata included (see `metadata_cache.rs`).
    pub(super) fn publish_current(
        &self,
        heap_ranges: bool,
        index_relations: &[u64],
        operation: impl FnOnce() -> Result<(), cntryl_midge::MidgeError>,
    ) -> Result<(), AdapterCommitError> {
        let controls = CURRENT_CONTROLS.with(|slot| slot.borrow().clone());
        self.publish_with_wait_observer(
            controls.as_ref(),
            || {
                let _in_flight = self.epochs.begin(
                    heap_ranges
                        .then_some(HeapChange::Family)
                        .into_iter()
                        .chain(index_relations.iter().copied().map(HeapChange::Relation)),
                );
                operation()
            },
            observe_publication_boundary,
        )
    }

    /// Publishes row writes `keys`, `heap_ranges` when the transaction also
    /// deleted key ranges, which may hold any relation's rows, and
    /// `index_relations` whose scalar index entries it wrote.
    pub(super) fn publish_rows_current(
        &self,
        keys: MutationKeys,
        heap_ranges: bool,
        index_relations: &[u64],
        operation: impl FnOnce() -> Result<(), cntryl_midge::MidgeError>,
    ) -> Result<(), AdapterCommitError> {
        let controls = CURRENT_CONTROLS.with(|slot| slot.borrow().clone());
        #[cfg(any(test, feature = "storage-test-hooks"))]
        let row_write = keys.has_keys();
        self.publish_controlled(
            controls.as_ref(),
            || {
                let _in_flight = self.epochs.begin(
                    keys.heap_changes(heap_ranges)
                        .chain(index_relations.iter().copied().map(HeapChange::Relation)),
                );
                let result = self.row_history.publish(keys, operation);
                #[cfg(any(test, feature = "storage-test-hooks"))]
                if row_write && result.is_ok() {
                    confirmation_test_hook::observe_confirmation();
                }
                result
            },
            observe_publication_boundary,
        )
    }

    #[cfg(test)]
    fn publish_with(
        &self,
        controls: Option<&StorageRequestContext<'_>>,
        operation: impl FnOnce() -> Result<(), cntryl_midge::MidgeError>,
    ) -> Result<(), AdapterCommitError> {
        self.publish_with_observer(controls, operation, |_| {})
    }

    #[cfg(test)]
    fn publish_with_observer(
        &self,
        controls: Option<&StorageRequestContext<'_>>,
        operation: impl FnOnce() -> Result<(), cntryl_midge::MidgeError>,
        observer: impl FnMut(PublicationBoundary),
    ) -> Result<(), AdapterCommitError> {
        let controls = controls.map(|controls| {
            PublicationWaitControls::default()
                .with_interruption(controls.interruption(), controls.memory())
        });
        self.publish_with_wait_observer(controls.as_ref(), operation, observer)
    }

    fn publish_with_wait_observer(
        &self,
        controls: Option<&PublicationWaitControls>,
        operation: impl FnOnce() -> Result<(), cntryl_midge::MidgeError>,
        observer: impl FnMut(PublicationBoundary),
    ) -> Result<(), AdapterCommitError> {
        self.publish_controlled(
            controls,
            || operation().map_err(AdapterCommitError::Native),
            observer,
        )
    }

    fn publish_controlled(
        &self,
        controls: Option<&PublicationWaitControls>,
        operation: impl FnOnce() -> Result<(), AdapterCommitError>,
        mut observer: impl FnMut(PublicationBoundary),
    ) -> Result<(), AdapterCommitError> {
        let _guard = self.lock(&self.mutex, controls, &mut observer)?;
        let result = operation();
        if matches!(
            &result,
            Err(AdapterCommitError::Native(
                cntryl_midge::MidgeError::OutcomeUnknown(_)
            ))
        ) {
            // Midge may still publish after an unknown response. Latch while
            // protected, before a waiter can enter another publication window.
            self.recovery_required.store(true, Ordering::Release);
            observer(PublicationBoundary::RecoveryLatched);
        }
        result
    }

    pub(super) fn with_current_operation<T>(
        &self,
        operation: impl FnOnce() -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        let controls = CURRENT_CONTROLS.with(|slot| slot.borrow().clone());
        let _guard = self
            .lock(
                &self.mutex,
                controls.as_ref(),
                &mut observe_publication_boundary,
            )
            .map_err(CassieError::from)?;
        operation()
    }

    /// Checks the captured database identity under the same mutex used by DROP.
    pub(super) fn with_current_cleanup_owner(
        &self,
        is_current: impl FnOnce() -> bool,
        operation: impl FnOnce() -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let controls = CURRENT_CONTROLS.with(|slot| slot.borrow().clone());
        let _guard = self
            .lock_recovery_checked(
                &self.mutex,
                controls.as_ref(),
                &mut observe_publication_boundary,
            )
            .map_err(CassieError::from)?;
        if !is_current() {
            return Ok(());
        }
        self.ensure_not_retiring().map_err(CassieError::from)?;
        operation()
    }

    fn with_operation<T, E>(
        &self,
        controls: &StorageRequestContext<'_>,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<CassieError>,
    {
        let controls = CURRENT_CONTROLS
            .with(|slot| slot.borrow().clone())
            .unwrap_or_default()
            .with_interruption(controls.interruption(), controls.memory());
        let _epoch = self
            .lock(&self.data_epoch_write, Some(&controls), &mut |_| {})
            .map_err(CassieError::from)
            .map_err(E::from)?;
        let _guard = self
            .lock(&self.mutex, Some(&controls), &mut |_| {})
            .map_err(CassieError::from)
            .map_err(E::from)?;
        operation()
    }
}

thread_local! {
    static CURRENT_CONTROLS: RefCell<Option<PublicationWaitControls>> = const { RefCell::new(None) };
}

/// A blocking call stack's current request, never a retained transaction token.
#[doc(hidden)]
pub struct NativePublicationControlScope {
    previous: Option<PublicationWaitControls>,
    _thread: PhantomData<Rc<()>>,
}

impl NativePublicationControlScope {
    #[doc(hidden)]
    pub fn check_interruption(controls: &StorageRequestContext<'_>) -> Result<(), CassieError> {
        CURRENT_CONTROLS.with(|slot| {
            if let Some(current) = slot.borrow().as_ref() {
                current.check_interruption()?;
            }
            controls.check_interruption()
        })
    }

    #[doc(hidden)]
    #[must_use]
    pub fn enter_for_rest(cancellation: &RequestCancellation, deadline: Instant) -> Self {
        let mut controls = CURRENT_CONTROLS
            .with(|slot| slot.borrow().clone())
            .unwrap_or_default();
        controls.rest.get_or_insert_with(|| RestWaitControls {
            cancellation: cancellation.clone(),
            deadline,
        });
        Self::replace(Some(controls))
    }

    /// Returns the REST deadline enclosing the current blocking worker.
    #[doc(hidden)]
    #[must_use]
    pub fn current_rest_deadline() -> Option<Instant> {
        CURRENT_CONTROLS.with(|slot| {
            slot.borrow()
                .as_ref()?
                .rest
                .as_ref()
                .map(|rest| rest.deadline)
        })
    }

    /// Adds an explicit replay cancellation handle to the ambient authority.
    #[doc(hidden)]
    #[must_use]
    pub fn enter_for_replay(cancellation: &RequestCancellation) -> Self {
        let mut controls = CURRENT_CONTROLS
            .with(|slot| slot.borrow().clone())
            .unwrap_or_default();
        controls.replay.push(cancellation.clone());
        Self::replace(Some(controls))
    }

    /// Checks the current call stack's combined cancellation and deadline.
    #[doc(hidden)]
    pub fn check_current() -> Result<(), CassieError> {
        CURRENT_CONTROLS.with(|slot| {
            slot.borrow()
                .as_ref()
                .map_or(Ok(()), PublicationWaitControls::check_interruption)
        })
    }

    pub(crate) fn current_request_controls() -> Option<NativeRequestControls> {
        CURRENT_CONTROLS.with(|slot| slot.borrow().as_ref().and_then(|value| value.query.clone()))
    }

    #[doc(hidden)]
    #[must_use]
    pub fn enter(controls: Option<&StorageRequestContext<'_>>) -> Self {
        let current = CURRENT_CONTROLS.with(|slot| slot.borrow().clone());
        Self::replace(match controls {
            Some(controls) => Some(
                current
                    .unwrap_or_default()
                    .with_interruption(controls.interruption(), controls.memory()),
            ),
            None => current,
        })
    }

    /// Retire request cancellation/deadline authority only for terminal cleanup
    /// or completion after a confirmed publication. Storage quarantine remains
    /// enforced independently by every publishing path.
    #[doc(hidden)]
    #[must_use]
    pub fn terminal_completion() -> Self {
        Self::replace(None)
    }

    fn replace(controls: Option<PublicationWaitControls>) -> Self {
        Self {
            previous: CURRENT_CONTROLS.with(|slot| slot.replace(controls)),
            _thread: PhantomData,
        }
    }
}

impl Drop for NativePublicationControlScope {
    fn drop(&mut self) {
        drop(CURRENT_CONTROLS.with(|slot| slot.replace(self.previous.take())));
    }
}

impl Midge {
    /// Sets both the per-family limit and the aggregate history limit.
    ///
    /// # Errors
    /// Returns an error if the requested limit cannot be installed before storage admission.
    pub fn configure_repeatable_history_budget(&self, bytes: usize) -> Result<(), CassieError> {
        self.publication.configure_history_budget(bytes)
    }

    /// Sets independent per-family and aggregate history limits.
    ///
    /// # Errors
    /// Returns an error if the requested limits cannot be installed before storage admission.
    pub fn configure_repeatable_history_budgets(
        &self,
        per_family: usize,
        aggregate: usize,
    ) -> Result<(), CassieError> {
        self.publication
            .configure_history_budgets(per_family, aggregate)
    }

    /// Reads the Cassie history ledger without requesting native Midge metrics.
    #[must_use]
    pub fn repeatable_history_memory_status(&self) -> RepeatableHistoryMemoryStatus {
        self.publication.history_memory_status()
    }

    ///
    /// # Errors
    /// Returns the recovery-required error when the publication coordinator is quarantined.
    pub fn check_storage_recovery_required(&self) -> Result<(), CassieError> {
        self.publication.ensure_recovered()
    }

    #[cfg(test)]
    pub fn observe_next_publication_wait_for_test(callback: impl FnOnce() + 'static) -> impl Drop {
        tests::next_wait(callback)
    }

    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    pub fn observe_next_row_commit_for_test(callback: impl FnOnce() + 'static) -> impl Drop {
        confirmation_test_hook::next_confirmation(callback)
    }

    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    pub fn latch_storage_recovery_required_for_test(&self) {
        let result =
            self.publication
                .observe_native::<()>(Err(cntryl_midge::MidgeError::OutcomeUnknown(
                    "controlled unconfirmed-write boundary".to_owned(),
                )));
        assert!(result.is_err());
    }

    ///
    /// # Errors
    /// Returns an error if history registration is interrupted or cannot be admitted.
    pub fn capture_repeatable_row_history(
        &self,
        database: &str,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Arc<RetainedRowHistory>, CassieError> {
        self.with_database_publication(database, controls, || {
            controls.check_interruption()?;
            let family = self.database_family(database)?;
            let publication = self.publication.family(family.id());
            self.publication
                .admit_tracked_write(|| row_history::RowHistory::register(&publication))
        })
    }

    pub(super) fn data_epoch_publication(
        &self,
        database: &str,
    ) -> Result<(cntryl_midge::ColumnFamilyId, Arc<DatabasePublication>), CassieError> {
        let family_id = self.database_family(database)?.id();
        Ok((family_id, self.publication.family(family_id)))
    }

    pub(super) fn data_epoch_publication_for_collection(
        &self,
        collection: &str,
    ) -> Result<(cntryl_midge::ColumnFamilyId, Arc<DatabasePublication>), CassieError> {
        let database = crate::catalog::relation_database_name(collection);
        self.data_epoch_publication(database.as_deref().unwrap_or(&self.default_database))
    }

    /// Guards a validation and publication window. Acquire any collection write gates first.
    ///
    /// # Errors
    /// Returns the operation error or an error produced while waiting for publication.
    pub fn with_database_publication<T, E>(
        &self,
        database: &str,
        controls: &StorageRequestContext<'_>,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<CassieError>,
    {
        let family = self.database_family(database)?;
        let gate = self.publication.family(family.id());
        gate.with_operation(controls, operation)
    }

    /// Guards publication for an exact physical owner captured earlier.
    /// The caller acquires any collection write gates first.
    ///
    /// # Errors
    /// Returns an error if the owner changed or the publication could not complete.
    #[doc(hidden)]
    pub fn with_expected_database_publication<T, E>(
        &self,
        expected: &crate::catalog::DatabaseMeta,
        controls: &StorageRequestContext<'_>,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<CassieError>,
    {
        let family = self.database_owner_handle(expected)?;
        self.publication
            .family(family.id())
            .with_operation(controls, || {
                self.with_database_owner(expected, operation)?
            })
    }
}

#[cfg(test)]
fn observe_publication_boundary(boundary: PublicationBoundary) {
    tests::observe_publication(boundary);
}
#[cfg(not(test))]
fn observe_publication_boundary(_: PublicationBoundary) {}

#[cfg(test)]
mod tests;
