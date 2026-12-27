//! Lets a statement wait for another transaction without a query worker.
//!
//! A statement that waits for a row or a unique key of an open transaction does
//! no work, and the owner may need the worker to end that transaction (#2069).
//! The statement gives its worker up for the wait and takes one again before it
//! takes any other lock: a thread that waits here holds nothing but claims, and
//! whoever waits for a claim has given its worker up as well.
//!
//! Returning statements queue in the order in which they woke. A freed worker
//! goes to them and to queued new statements by turns, so neither many woken
//! statements nor a stream of new ones keeps the other side waiting.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use parking_lot::{Condvar, Mutex};

use super::{QueryWorkerPermit, RunningQueryGuard, RuntimeState};

/// Interval at which a returning statement re-checks cancellation and deadline.
const RETURN_SLICE: Duration = Duration::from_millis(25);

/// The worker of one running statement, absent while the statement waits.
pub(super) type WorkerSlot = Arc<Mutex<Option<QueryWorkerPermit>>>;

thread_local! {
    static STATEMENT_WORKERS: RefCell<Vec<WorkerSlot>> = const { RefCell::new(Vec::new()) };
}

/// A running statement that stays on its thread, so that a wait deep in its
/// execution finds the worker to give up.
pub(crate) struct ThreadStatement {
    _running: RunningQueryGuard,
    _thread_bound: PhantomData<*const ()>,
}

impl RunningQueryGuard {
    pub(crate) fn on_this_thread(self) -> ThreadStatement {
        STATEMENT_WORKERS.with_borrow_mut(|workers| workers.push(Arc::clone(&self.worker)));
        ThreadStatement {
            _running: self,
            _thread_bound: PhantomData,
        }
    }
}

impl Drop for ThreadStatement {
    fn drop(&mut self) {
        STATEMENT_WORKERS.with_borrow_mut(|workers| {
            workers.pop();
        });
    }
}

#[derive(Debug, Default)]
pub(super) struct WorkerReturns {
    state: Mutex<ReturnState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct ReturnState {
    /// Tickets of the statements that want a worker again, oldest first.
    returning: VecDeque<u64>,
    /// Tickets that own a freed worker and have not picked it up yet.
    handed: Vec<u64>,
    next_ticket: u64,
    /// New statements that queue for a worker.
    queued_statements: usize,
    new_statement_next: bool,
}

/// Counts one new statement while it queues for a worker.
pub(super) struct QueuedStatement<'a>(&'a WorkerReturns);

impl WorkerReturns {
    pub(super) fn queue_new_statement(&self) -> QueuedStatement<'_> {
        self.state.lock().queued_statements += 1;
        QueuedStatement(self)
    }
}

impl Drop for QueuedStatement<'_> {
    fn drop(&mut self) {
        self.0.state.lock().queued_statements -= 1;
    }
}

impl RuntimeState {
    /// New statements that wait for a query worker right now.
    #[cfg(any(test, feature = "transport-test-hooks"))]
    #[doc(hidden)]
    #[must_use]
    pub fn queued_statement_count(&self) -> usize {
        self.worker_returns.state.lock().queued_statements
    }

    /// Whether a statement on this thread already owns a worker that the
    /// statements it evaluates can share.
    pub(crate) fn thread_holds_query_worker(self: &Arc<Self>) -> bool {
        STATEMENT_WORKERS.with_borrow(|workers| {
            workers.iter().any(|slot| {
                slot.lock()
                    .as_ref()
                    .is_some_and(|worker| worker.belongs_to(self))
            })
        })
    }

    /// Starts a statement that runs on this thread, if a worker is free.
    pub(crate) fn try_begin_running_statement(self: &Arc<Self>) -> Option<ThreadStatement> {
        self.try_begin_running_query()
            .map(RunningQueryGuard::on_this_thread)
    }

    /// Hands the worker of a finished permit to a returning statement, or frees
    /// it when new statements are next or nobody returns.
    pub(super) fn release_query_worker(&self) {
        let returns = &self.worker_returns;
        let mut state = returns.state.lock();
        // A read of the activity can run beside a full set of workers. Its extra
        // worker is not for another statement.
        let within_limit = self.active_query_permits.load(Ordering::SeqCst)
            <= self.limits.max_query_workers.max(1) as u64;
        if within_limit && (!state.new_statement_next || state.queued_statements == 0) {
            if let Some(ticket) = state.returning.pop_front() {
                // The worker stays counted. Only its owner changes.
                state.handed.push(ticket);
                state.new_statement_next = true;
                drop(state);
                returns.changed.notify_all();
                return;
            }
        }
        state.new_statement_next = false;
        // Under the lock, so that a statement that starts to return now sees
        // the free worker.
        self.active_query_permits.fetch_sub(1, Ordering::SeqCst);
        drop(state);
        // Only admitted sockets can wait. Wake all so a woken waiter that is
        // canceled cannot strand unused capacity behind its peers.
        self.query_permit_released.notify_waiters();
    }

    /// Runs `wait`, which waits for another transaction, without the worker of
    /// the statement on this thread. A failed wait ends the statement, which
    /// then unwinds without a worker.
    ///
    /// The caller must not hold a lock that a running statement can wait for.
    ///
    /// # Errors
    ///
    /// Returns the error of `wait`, or the cancellation or deadline error of
    /// the statement while it queues for a worker.
    pub(crate) fn wait_without_worker(
        self: &Arc<Self>,
        controls: &QueryExecutionControls,
        wait: impl FnOnce() -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let slot = self.give_up_statement_worker();
        wait()?;
        if let Some(slot) = slot {
            let worker = self.reserve_returning_worker(controls)?;
            *slot.lock() = Some(worker);
        }
        Ok(())
    }

    /// Frees every worker of this thread and returns the slot of the outermost
    /// one. The thread needs one worker to go on, and taking several one after
    /// the other could deadlock with another thread that does the same.
    fn give_up_statement_worker(self: &Arc<Self>) -> Option<WorkerSlot> {
        STATEMENT_WORKERS.with_borrow(|slots| {
            let mut outermost = None;
            for slot in slots {
                let worker = slot.lock().take_if(|worker| worker.belongs_to(self));
                if worker.is_some() && outermost.is_none() {
                    outermost = Some(Arc::clone(slot));
                }
            }
            outermost
        })
    }

    fn reserve_returning_worker(
        self: &Arc<Self>,
        controls: &QueryExecutionControls,
    ) -> Result<QueryWorkerPermit, CassieError> {
        let returns = &self.worker_returns;
        let mut state = returns.state.lock();
        let ticket = state.next_ticket;
        state.next_ticket = ticket.wrapping_add(1);
        state.returning.push_back(ticket);
        loop {
            // A handed worker comes first: its owner must always pick it up.
            if let Some(handed) = state.handed.iter().position(|handed| *handed == ticket) {
                state.handed.swap_remove(handed);
                return Ok(QueryWorkerPermit::of_active_worker(Arc::clone(self)));
            }
            if let Err(error) = controls.check_interruption() {
                state.returning.retain(|returning| *returning != ticket);
                return Err(error);
            }
            if state.returning.front() == Some(&ticket) {
                if let Some(worker) = self.try_reserve_query_worker() {
                    state.returning.pop_front();
                    state.new_statement_next = true;
                    drop(state);
                    // More than one worker may be free for the next in line.
                    returns.changed.notify_all();
                    return Ok(worker);
                }
            }
            returns.changed.wait_for(&mut state, RETURN_SLICE);
        }
    }
}

#[cfg(test)]
#[path = "worker_returns_tests.rs"]
mod tests;
