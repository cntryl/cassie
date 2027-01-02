//! Running statements and the writers that wait for them.
//!
//! A statement that may change something holds the publication lock for reading
//! while it runs. A statement that only reads holds [`StatementResources::running_reads`]
//! instead, so a snapshot of a repeatable transaction, which takes the publication
//! lock alone, does not wait for it. A schema change takes the publication lock
//! while no read runs. Every statement takes the publication lock first and the
//! lock of the reads second, and a schema change never waits for one of the two
//! while it holds the other.
//!
//! The publication lock permits recursive reads, so readers never queue behind
//! a waiting writer. Statements retain a read guard during execution and yield
//! it while waiting on a row owner. When readers overlap continuously, an
//! exclusive capture would never run. A writer therefore announces its intent,
//! and new top-level statements are held back at entry for a short time, so that
//! the running ones can end and let the writer in.
//!
//! A statement that outlasts this time keeps the writer waiting whatever the new
//! ones do, so they run beside it until it has ended. Only then are new
//! statements held back again, for twice as long. A statement nested on a thread
//! that already entered one never yields, because the writer is waiting for that
//! thread. The yield is bounded, so an entry this bookkeeping cannot see as
//! nested (for example on another thread) delays a writer instead of
//! deadlocking with it.

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{
    ArcRwLockReadGuard, Condvar, Mutex, RawRwLockRecursive, RecursiveRwLock,
    RecursiveRwLockWriteGuard,
};

use super::Cassie;
use crate::sql::ast::{QueryStatement, SessionObjectStatement};
use crate::sql::binder::cte_bodies::cte_is_modifying;
use cassie_runtime::backend_wait::WaitKind;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

/// How long new statements are first held back for a waiting writer.
const FIRST_HOLD: Duration = Duration::from_millis(250);
/// Longest a new statement defers to waiting writers before it proceeds.
const STATEMENT_YIELD_LIMIT: Duration = Duration::from_secs(5);
/// Interval at which a yielding statement re-checks cancellation and deadline.
const STATEMENT_YIELD_SLICE: Duration = Duration::from_millis(5);

thread_local! {
    /// By [`Awaited`], like `BEGAN_AFTER`.
    static STATEMENT_DEPTH: [Cell<usize>; 2] = const { [Cell::new(0), Cell::new(0)] };
    /// The hold after which this thread's outermost statement began, while the
    /// statement is counted as a running one.
    static BEGAN_AFTER: [Cell<Option<u64>>; 2] = const { [Cell::new(None), Cell::new(None)] };
    static CATALOG_READS: RefCell<Vec<StatementCatalogRead>> = const { RefCell::new(Vec::new()) };
}

type CatalogReadGuard = ArcRwLockReadGuard<RawRwLockRecursive, ()>;

/// What a statement may do while it runs.
#[derive(Clone, Copy)]
pub(super) struct StatementEffect {
    /// It changes no row and no definition. Only a sequence can still advance,
    /// see [`hold_publication_for_sequence`].
    reads_only: bool,
    /// It changes rows itself, not by a CALL or a data-changing WITH query.
    direct_row_statement: bool,
}

impl StatementEffect {
    pub(super) fn of(statement: &QueryStatement) -> Self {
        let row_ctes = match statement {
            QueryStatement::Insert(statement) => Some(&statement.ctes),
            QueryStatement::Update(statement) => Some(&statement.ctes),
            QueryStatement::Delete(statement) => Some(&statement.ctes),
            QueryStatement::Merge(statement) => Some(&statement.ctes),
            _ => None,
        };
        Self {
            reads_only: Self::reads_only(statement),
            direct_row_statement: row_ctes.is_some_and(|ctes| !ctes.iter().any(cte_is_modifying)),
        }
    }

    pub(super) const fn may_change(self) -> bool {
        !self.reads_only
    }

    fn reads_only(statement: &QueryStatement) -> bool {
        match statement {
            QueryStatement::Select(select) => !select.ctes.iter().any(cte_is_modifying),
            QueryStatement::Show(_) => true,
            QueryStatement::Explain(explain) => {
                !explain.analyze || Self::reads_only(&explain.statement.statement)
            }
            QueryStatement::SessionObject(SessionObjectStatement::DeclareCursor(cursor)) => {
                Self::reads_only(&cursor.query.statement)
            }
            _ => false,
        }
    }
}

struct StatementCatalogRead {
    guard: Option<CatalogReadGuard>,
    catalog_publication: Arc<RecursiveRwLock<()>>,
    effect: StatementEffect,
}

impl StatementCatalogRead {
    fn belongs_to(&self, resources: &StatementResources) -> bool {
        self.guard.is_some()
            && Arc::ptr_eq(&self.catalog_publication, &resources.catalog_publication)
    }
}

/// Scopes one statement's read guard to the synchronous execution thread.
pub(super) struct StatementCatalogReadScope {
    _thread_bound: PhantomData<*const ()>,
}

impl StatementCatalogReadScope {
    /// Waits while a writer publishes.
    ///
    /// # Errors
    ///
    /// Returns the cancellation or deadline error observed while waiting.
    pub(super) fn enter(
        resources: &StatementResources,
        effect: StatementEffect,
        controls: &QueryExecutionControls,
    ) -> Result<Self, CassieError> {
        let mut wait = None;
        let guard = loop {
            if let Some(guard) = resources.try_enter(effect, STATEMENT_YIELD_SLICE) {
                break guard;
            }
            wait.get_or_insert_with(|| {
                cassie_runtime::backend_wait::wait(WaitKind::CatalogPublication)
            });
            controls.check_interruption()?;
        };
        CATALOG_READS.with_borrow_mut(|reads| {
            reads.push(StatementCatalogRead {
                guard: Some(guard),
                catalog_publication: Arc::clone(&resources.catalog_publication),
                effect,
            });
        });
        Ok(Self {
            _thread_bound: PhantomData,
        })
    }
}

impl Drop for StatementCatalogReadScope {
    fn drop(&mut self) {
        CATALOG_READS.with_borrow_mut(|reads| {
            reads.pop();
        });
    }
}

/// Keeps a snapshot from being taken while a read on this thread advances a
/// sequence, which changes storage and the catalog. `None` when the thread runs
/// no read, or holds the publication lock already.
///
/// # Errors
///
/// Returns the cancellation or deadline error observed while waiting.
pub(crate) fn hold_publication_for_sequence() -> Result<Option<CatalogReadGuard>, CassieError> {
    let lock = CATALOG_READS.with_borrow(|reads| {
        let holds_publication = reads
            .iter()
            .any(|entry| entry.guard.is_some() && entry.effect.may_change());
        let read = reads.last().filter(|_| !holds_publication)?;
        Some(Arc::clone(&read.catalog_publication))
    });
    let Some(lock) = lock else {
        return Ok(None);
    };
    let mut wait = None;
    loop {
        if let Some(guard) = lock.try_read_arc_for(STATEMENT_YIELD_SLICE) {
            return Ok(Some(guard));
        }
        wait.get_or_insert_with(|| {
            cassie_runtime::backend_wait::wait(WaitKind::CatalogPublication)
        });
        crate::midge::adapter::PublicationControlScope::check_current()?;
    }
}

/// What a waiting statement gives up, and must take again before it goes on.
pub(crate) struct StatementResources {
    pub(super) catalog_publication: Arc<RecursiveRwLock<()>>,
    /// Held for reading by each statement that only reads.
    pub(super) running_reads: Arc<RecursiveRwLock<()>>,
    /// Holds statements back for a schema change, which waits for all of them.
    pub(super) publication_intent: Arc<PublicationIntent>,
    /// Holds statements back for a snapshot, which waits for those that change
    /// something.
    pub(super) snapshot_intent: PublicationIntent,
    pub(super) runtime: Arc<crate::runtime::RuntimeState>,
    pub(super) midge: Arc<cassie_storage::adapter::Midge>,
    pub(super) advisory_locks: Arc<super::advisory_locks::AdvisoryLocks>,
}

impl std::fmt::Debug for StatementResources {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StatementResources")
            .finish_non_exhaustive()
    }
}

impl Cassie {
    /// A row mutation inside a CALL or data-changing WITH query.
    pub(crate) fn has_enclosing_row_statement(&self) -> bool {
        CATALOG_READS.with_borrow(|reads| {
            reads.iter().any(|entry| {
                !entry.effect.direct_row_statement && entry.belongs_to(&self.statement_resources)
            })
        })
    }

    /// See [`StatementResources::wait_without`].
    pub(crate) fn wait_without_statement_resources(
        &self,
        controls: &QueryExecutionControls,
        wait: impl FnOnce() -> Result<(), CassieError>,
    ) -> Result<bool, CassieError> {
        self.statement_resources.wait_without(controls, wait)
    }
}

impl StatementResources {
    /// The lock that a statement with `effect` holds while it runs, unless a
    /// writer keeps it out for longer than about `limit`.
    fn try_enter(&self, effect: StatementEffect, limit: Duration) -> Option<CatalogReadGuard> {
        let publication = self.catalog_publication.try_read_arc_for(limit)?;
        if effect.may_change() {
            return Some(publication);
        }
        self.running_reads.try_read_arc_for(limit)
    }

    /// The publication lock while no statement runs at all, or `None` when one
    /// still does after about `limit`.
    pub(super) fn try_exclude_statements(
        &self,
        limit: Duration,
    ) -> Option<RecursiveRwLockWriteGuard<'_, ()>> {
        // A running read may need the publication lock to end, so the wait for
        // the reads comes before that lock is taken.
        drop(self.running_reads.try_write_for(limit)?);
        let publication = self.catalog_publication.try_write_for(limit)?;
        // No read can begin from here on, but one may have begun meanwhile.
        let has_reads = self.running_reads.try_write().is_none();
        (!has_reads).then_some(publication)
    }

    /// Runs only the registry wait for another transaction, without this
    /// engine's statement readers and without the query worker: the owner may
    /// need either to end. Returns whether a containing command may still
    /// depend on old bindings.
    ///
    /// Afterwards the worker comes first and the readers second, as at the start
    /// of a statement. A schema change holds a worker while it waits for the
    /// readers to leave, so a reader must never wait for a worker.
    pub(crate) fn wait_without(
        &self,
        controls: &QueryExecutionControls,
        wait: impl FnOnce() -> Result<(), CassieError>,
    ) -> Result<bool, CassieError> {
        let (left, enclosing_statement) = CATALOG_READS.with_borrow_mut(|reads| {
            let mut left = Vec::new();
            let mut enclosing_statement = false;
            for (position, entry) in reads.iter_mut().enumerate() {
                if entry.belongs_to(self) {
                    entry.guard.take();
                    left.push((position, entry.effect));
                    enclosing_statement |= !entry.effect.direct_row_statement;
                }
            }
            (left, enclosing_statement)
        });

        // No writer waits for a statement without a guard.
        let counted_by = [&*self.publication_intent, &self.snapshot_intent]
            .map(|intent| (!left.is_empty() && intent.leave()).then_some(intent));

        // The registry releases its mutex before this call returns. A failed
        // wait unwinds the command without competing for a worker or for
        // publication again.
        self.runtime.wait_without_worker(controls, wait)?;
        if left.is_empty() {
            return Ok(enclosing_statement);
        }
        for (position, effect) in left {
            let guard = loop {
                controls.check_interruption()?;
                self.midge.check_storage_recovery_required()?;
                if let Some(guard) = self.try_enter(effect, Duration::from_millis(2)) {
                    break guard;
                }
            };
            CATALOG_READS.with_borrow_mut(|reads| reads[position].guard = Some(guard));
        }
        for intent in counted_by.into_iter().flatten() {
            intent.count_statement();
        }
        controls.check_interruption()?;
        Ok(enclosing_statement)
    }
}

#[derive(Default)]
struct IntentState {
    writers: usize,
    yielding: usize,
    /// The running statements that began before the last hold.
    older: usize,
    /// The running statements that began after it.
    newer: usize,
    /// The number of holds so far.
    holds: u64,
    hold: Option<Hold>,
}

/// A time in which new statements wait for the running ones to end.
#[derive(Clone, Copy)]
struct Hold {
    until: Instant,
    length: Duration,
}

impl IntentState {
    /// Whether a statement that would begin at `now` waits for a writer. The
    /// first one that asks after a pause begins a hold.
    fn holds_back(&mut self, now: Instant) -> bool {
        if self.writers == 0 {
            return false;
        }
        let length = match self.hold {
            Some(hold) if now < hold.until => return true,
            // The writer still waits for a statement that outlasted the hold.
            // Without one, statements get as much time as they were held back.
            Some(hold) if self.older > 0 || now < hold.until + hold.length => return false,
            Some(hold) => (hold.length * 2).min(STATEMENT_YIELD_LIMIT),
            None => FIRST_HOLD,
        };
        self.older += std::mem::take(&mut self.newer);
        self.holds += 1;
        self.hold = Some(Hold {
            until: now + length,
            length,
        });
        true
    }

    /// Counts a statement as running. Returns the hold after which it began.
    fn begin(&mut self) -> u64 {
        self.newer += 1;
        self.holds
    }

    fn end(&mut self, began_after: u64) {
        let running = if began_after == self.holds {
            &mut self.newer
        } else {
            &mut self.older
        };
        *running = running.saturating_sub(1);
    }
}

/// What the writers of a [`PublicationIntent`] want to do.
#[derive(Clone, Copy, Default)]
enum Awaited {
    #[default]
    SchemaChange,
    Snapshot,
}

#[derive(Default)]
pub(crate) struct PublicationIntent {
    awaited: Awaited,
    state: Mutex<IntentState>,
    changed: Condvar,
}

/// Held by a writer from before it first tries the exclusive publication
/// guard until it has finished with it.
pub(crate) struct WriterIntent<'a> {
    intent: &'a PublicationIntent,
}

/// Held by a top-level statement for as long as it holds its publication read
/// guard. It stays on the entering thread.
pub(crate) struct StatementEntry<'a> {
    intent: &'a PublicationIntent,
    _thread_bound: PhantomData<*const ()>,
}

impl PublicationIntent {
    /// The intent of snapshots, which wait for changing statements only.
    pub(super) fn of_snapshots() -> Self {
        Self {
            awaited: Awaited::Snapshot,
            ..Self::default()
        }
    }

    fn with_depth<T>(&self, operation: impl FnOnce(&Cell<usize>) -> T) -> T {
        STATEMENT_DEPTH.with(|depths| operation(&depths[self.awaited as usize]))
    }

    fn with_began_after<T>(&self, operation: impl FnOnce(&Cell<Option<u64>>) -> T) -> T {
        BEGAN_AFTER.with(|began| operation(&began[self.awaited as usize]))
    }

    pub(crate) fn announce(&self) -> WriterIntent<'_> {
        self.state.lock().writers += 1;
        WriterIntent { intent: self }
    }

    /// Enters a statement, first yielding to waiting writers unless this
    /// thread is already inside a statement.
    ///
    /// # Errors
    ///
    /// Returns the cancellation or deadline error observed while yielding.
    pub(crate) fn enter_statement(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<StatementEntry<'_>, CassieError> {
        if self.with_depth(Cell::get) == 0 {
            self.yield_to_writers(controls)?;
            self.count_statement();
        }
        self.with_depth(|depth| depth.set(depth.get().saturating_add(1)));
        Ok(StatementEntry {
            intent: self,
            _thread_bound: PhantomData,
        })
    }

    fn yield_to_writers(&self, controls: &QueryExecutionControls) -> Result<(), CassieError> {
        let mut state = self.state.lock();
        if state.writers == 0 {
            return Ok(());
        }
        let started = Instant::now();
        state.yielding += 1;
        let mut outcome = Ok(());
        while started.elapsed() < STATEMENT_YIELD_LIMIT && state.holds_back(Instant::now()) {
            self.changed.wait_for(&mut state, STATEMENT_YIELD_SLICE);
            outcome = controls.check_interruption();
            if outcome.is_err() {
                break;
            }
        }
        state.yielding -= 1;
        outcome
    }

    /// Counts this thread's statement among those that a writer waits for.
    fn count_statement(&self) {
        let began_after = self.state.lock().begin();
        self.with_began_after(|slot| slot.set(Some(began_after)));
    }

    /// Stops counting this thread's statement. Returns whether it was counted.
    fn leave(&self) -> bool {
        let began_after = self.with_began_after(Cell::take);
        if let Some(began_after) = began_after {
            self.state.lock().end(began_after);
        }
        began_after.is_some()
    }

    #[cfg(test)]
    pub(crate) fn yielding_statements(&self) -> usize {
        self.state.lock().yielding
    }
}

impl Drop for WriterIntent<'_> {
    fn drop(&mut self) {
        let mut state = self.intent.state.lock();
        state.writers = state.writers.saturating_sub(1);
        // The next writer waits for other statements.
        if state.writers == 0 || state.older == 0 {
            state.hold = None;
        }
        drop(state);
        self.intent.changed.notify_all();
    }
}

impl Drop for StatementEntry<'_> {
    fn drop(&mut self) {
        let depth = self.intent.with_depth(Cell::get).saturating_sub(1);
        self.intent.with_depth(|current| current.set(depth));
        if depth == 0 {
            self.intent.leave();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;
    use cassie_runtime::controls::QueryCancellationHandle;

    fn canceled_controls() -> QueryExecutionControls {
        let cancellation = QueryCancellationHandle::new();
        cancellation.cancel();
        QueryExecutionControls::with_cancellation(
            &CassieRuntimeLimits::default(),
            Instant::now(),
            cancellation,
        )
    }

    #[test]
    fn should_enter_without_yielding_when_no_writer_is_waiting() {
        // Arrange
        let intent = PublicationIntent::default();

        // Act
        let entry = intent.enter_statement(&canceled_controls());

        // Assert
        assert!(entry.is_ok());
    }

    #[test]
    fn should_observe_cancellation_while_yielding_to_a_writer() {
        // Arrange
        let intent = PublicationIntent::default();
        let _writer = intent.announce();

        // Act
        let entry = intent.enter_statement(&canceled_controls());

        // Assert
        assert!(matches!(entry, Err(CassieError::QueryCanceled)));
        assert_eq!(intent.yielding_statements(), 0);
    }

    #[test]
    fn should_not_yield_for_a_statement_nested_on_the_entering_thread() {
        // Arrange
        let intent = PublicationIntent::default();
        let outer = intent.enter_statement(&canceled_controls());
        let _writer = intent.announce();

        // Act
        let nested = intent.enter_statement(&canceled_controls());

        // Assert
        assert!(outer.is_ok());
        assert!(nested.is_ok());
    }

    #[test]
    fn should_yield_again_after_the_outer_statement_ends() {
        // Arrange
        let intent = PublicationIntent::default();
        let outer = intent.enter_statement(&canceled_controls());
        drop(outer);
        let _writer = intent.announce();

        // Act
        let entry = intent.enter_statement(&canceled_controls());

        // Assert
        assert!(matches!(entry, Err(CassieError::QueryCanceled)));
    }

    /// Refs #2918.
    #[test]
    fn should_not_count_a_snapshot_for_a_statement_of_the_other_intent() {
        // Arrange
        let schema_changes = PublicationIntent::default();
        let snapshots = PublicationIntent::of_snapshots();
        let _snapshot = snapshots.announce();

        // Act
        let read = schema_changes.enter_statement(&canceled_controls());
        let change = snapshots.enter_statement(&canceled_controls());

        // Assert
        assert!(read.is_ok());
        assert!(matches!(change, Err(CassieError::QueryCanceled)));
    }

    #[test]
    fn should_release_yielding_statements_when_the_writer_finishes() {
        // Arrange
        let intent = std::sync::Arc::new(PublicationIntent::default());
        let writer = intent.announce();
        let statement_intent = std::sync::Arc::clone(&intent);
        let statement = std::thread::spawn(move || {
            let controls = QueryExecutionControls::from_limits(
                &CassieRuntimeLimits::default(),
                Instant::now(),
            );
            statement_intent.enter_statement(&controls).is_ok()
        });
        let hang_guard = Instant::now() + Duration::from_secs(4);
        while intent.yielding_statements() == 0 && Instant::now() < hang_guard {
            std::thread::yield_now();
        }
        let yielding = intent.yielding_statements();

        // Act
        drop(writer);
        let entered = statement.join().expect("statement thread");

        // Assert
        assert_eq!(yielding, 1);
        assert!(entered);
    }

    #[test]
    fn should_admit_statements_beside_one_that_outlasts_the_hold() {
        // Arrange
        let mut state = IntentState {
            writers: 1,
            ..IntentState::default()
        };
        let long = state.begin();
        let start = Instant::now();
        let at = |elapsed: Duration| start + elapsed;

        // Act
        let first = state.holds_back(at(Duration::ZERO));
        let beside_the_long_one = [FIRST_HOLD, FIRST_HOLD * 100].map(|elapsed| {
            let is_held_back = state.holds_back(at(elapsed));
            let short = state.begin();
            state.end(short);
            is_held_back
        });

        // Assert
        assert!(first);
        assert_eq!(beside_the_long_one, [false, false]);
        assert_eq!((state.older, state.newer), (1, 0));
        state.end(long);
        assert_eq!(state.older, 0);
    }

    #[test]
    fn should_hold_statements_back_for_longer_after_a_long_one_ended() {
        // Arrange
        let mut state = IntentState {
            writers: 1,
            ..IntentState::default()
        };
        let long = state.begin();
        let start = Instant::now();
        state.holds_back(start);
        let open = start + FIRST_HOLD;
        state.holds_back(open);
        let overlapping = state.begin();
        state.end(long);

        // Act
        let while_open = state.holds_back(open);
        let next = open + FIRST_HOLD;
        let again = [Duration::ZERO, FIRST_HOLD, FIRST_HOLD * 2]
            .map(|elapsed| state.holds_back(next + elapsed));

        // Assert
        assert!(!while_open);
        assert_eq!(again, [true, true, false]);
        assert_eq!(state.older, 1, "the hold waits for the overlapping one");
        state.end(overlapping);
        assert_eq!(state.older, 0);
    }

    #[test]
    fn should_stop_counting_a_statement_when_it_ends() {
        // Arrange
        let intent = PublicationIntent::default();
        let running = || {
            let state = intent.state.lock();
            state.older + state.newer
        };

        // Act
        let outer = intent.enter_statement(&canceled_controls());
        let nested = intent.enter_statement(&canceled_controls());
        let during = running();
        drop(nested);
        drop(outer);

        // Assert
        assert_eq!(during, 1);
        assert_eq!(running(), 0);
    }
}
