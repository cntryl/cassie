//! Writer intent for the catalog publication lock.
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

use parking_lot::{ArcRwLockReadGuard, Condvar, Mutex, RawRwLockRecursive, RecursiveRwLock};

use super::Cassie;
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
    static STATEMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
    /// The hold after which this thread's outermost statement began, while the
    /// statement is counted as a running one.
    static BEGAN_AFTER: Cell<Option<u64>> = const { Cell::new(None) };
    static CATALOG_READS: RefCell<Vec<StatementCatalogRead>> = const { RefCell::new(Vec::new()) };
}

type CatalogReadGuard = ArcRwLockReadGuard<RawRwLockRecursive, ()>;

struct StatementCatalogRead {
    guard: Option<CatalogReadGuard>,
    direct_row_statement: bool,
}

impl StatementCatalogRead {
    fn belongs_to(&self, lock: &Arc<RecursiveRwLock<()>>) -> bool {
        self.guard
            .as_ref()
            .is_some_and(|guard| Arc::ptr_eq(CatalogReadGuard::rwlock(guard), lock))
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
        lock: &Arc<RecursiveRwLock<()>>,
        direct_row_statement: bool,
        controls: &QueryExecutionControls,
    ) -> Result<Self, CassieError> {
        let mut wait = None;
        let guard = loop {
            if let Some(guard) = lock.try_read_arc_for(STATEMENT_YIELD_SLICE) {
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
                direct_row_statement,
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

/// What a waiting statement gives up, and must take again before it goes on.
pub(crate) struct StatementResources {
    pub(super) catalog_publication: Arc<RecursiveRwLock<()>>,
    pub(super) publication_intent: Arc<PublicationIntent>,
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
                !entry.direct_row_statement && entry.belongs_to(&self.catalog_publication)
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
        let lock = &self.catalog_publication;
        let (positions, enclosing_statement) = CATALOG_READS.with_borrow_mut(|reads| {
            let mut positions = Vec::new();
            let mut enclosing_statement = false;
            for (position, entry) in reads.iter_mut().enumerate() {
                if entry.belongs_to(lock) {
                    entry.guard.take();
                    positions.push(position);
                    enclosing_statement |= !entry.direct_row_statement;
                }
            }
            (positions, enclosing_statement)
        });

        // No writer waits for a statement without a guard.
        let was_counted = !positions.is_empty() && self.publication_intent.leave();

        // The registry releases its mutex before this call returns. A failed
        // wait unwinds the command without competing for a worker or for
        // publication again.
        self.runtime.wait_without_worker(controls, wait)?;
        let Some((&first, remaining)) = positions.split_first() else {
            return Ok(enclosing_statement);
        };
        let guard = loop {
            controls.check_interruption()?;
            self.midge.check_storage_recovery_required()?;
            if let Some(guard) = lock.try_read_arc_for(Duration::from_millis(2)) {
                break guard;
            }
        };
        CATALOG_READS.with_borrow_mut(|reads| {
            reads[first].guard = Some(guard);
            for &position in remaining {
                reads[position].guard = Some(lock.read_arc());
            }
        });
        if was_counted {
            self.publication_intent.count_statement();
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

#[derive(Default)]
pub(crate) struct PublicationIntent {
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
        if STATEMENT_DEPTH.with(Cell::get) == 0 {
            self.yield_to_writers(controls)?;
            self.count_statement();
        }
        STATEMENT_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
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
        BEGAN_AFTER.set(Some(self.state.lock().begin()));
    }

    /// Stops counting this thread's statement. Returns whether it was counted.
    fn leave(&self) -> bool {
        let began_after = BEGAN_AFTER.take();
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
        let depth = STATEMENT_DEPTH.with(Cell::get).saturating_sub(1);
        STATEMENT_DEPTH.with(|current| current.set(depth));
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
