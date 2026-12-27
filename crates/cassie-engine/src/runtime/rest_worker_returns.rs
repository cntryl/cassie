//! Lets a REST request wait for another transaction without its worker.
//!
//! As a SQL statement does (see `worker_returns`), a request that waits for a
//! row gives its worker to other requests and takes one again before it goes
//! on. The request holds no lock while it waits. Its deadline bounds both waits.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use cassie_runtime::CassieError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::RuntimeState;

/// Interval at which a returning request re-checks cancellation and deadline.
const RETURN_SLICE: Duration = Duration::from_millis(25);

thread_local! {
    static REST_WORKER: RefCell<Option<OwnedSemaphorePermit>> = const { RefCell::new(None) };
}

/// The worker of the request that runs on this thread, so that a wait deep in
/// its execution finds it. Dropping it frees the worker.
pub struct ThreadRestWorker {
    _thread_bound: PhantomData<*const ()>,
}

impl Drop for ThreadRestWorker {
    fn drop(&mut self) {
        REST_WORKER.with_borrow_mut(Option::take);
    }
}

impl RuntimeState {
    /// Keeps `permit` for the request on this thread until the result drops.
    #[must_use]
    pub fn hold_rest_worker(permit: OwnedSemaphorePermit) -> ThreadRestWorker {
        REST_WORKER.set(Some(permit));
        ThreadRestWorker {
            _thread_bound: PhantomData,
        }
    }

    /// Runs `wait`, which waits for another transaction, without the REST
    /// worker of this thread, if it has one. `check` ends the return to a
    /// worker when the request is canceled or late.
    ///
    /// # Errors
    ///
    /// Returns the error of `wait` or of `check`.
    pub(crate) fn wait_without_rest_worker(
        &self,
        check: impl Fn() -> Result<(), CassieError>,
        wait: impl FnOnce() -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let is_held = REST_WORKER.with_borrow_mut(Option::take).is_some();
        wait()?;
        if is_held {
            let permit = returned_worker(&self.rest_blocking_workers, check)?;
            REST_WORKER.set(Some(permit));
        }
        Ok(())
    }
}

/// Queues for a worker. New requests are refused while none is free, so they
/// cannot get ahead of the ones that return.
fn returned_worker(
    workers: &Arc<Semaphore>,
    check: impl Fn() -> Result<(), CassieError>,
) -> Result<OwnedSemaphorePermit, CassieError> {
    let runtime = tokio::runtime::Handle::try_current()
        .map_err(|error| CassieError::Execution(format!("REST worker runtime: {error}")))?;
    runtime.block_on(async {
        let mut worker = std::pin::pin!(Arc::clone(workers).acquire_owned());
        loop {
            check()?;
            if let Ok(permit) = tokio::time::timeout(RETURN_SLICE, &mut worker).await {
                return permit
                    .map_err(|error| CassieError::Execution(format!("REST workers: {error}")));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;

    /// A runtime with one REST worker.
    fn state() -> RuntimeState {
        let limits = CassieRuntimeLimits {
            rest_max_blocking_workers: 1,
            ..CassieRuntimeLimits::default()
        };
        RuntimeState::new(limits).expect("runtime state")
    }

    /// Refs #2121.
    #[test]
    fn should_give_the_worker_of_a_waiting_request_to_another_one() {
        // Arrange
        let state = state();
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _entered = tokio.enter();
        let held =
            RuntimeState::hold_rest_worker(state.try_begin_rest_worker().expect("a free worker"));
        let mut during = false;

        // Act
        let waited = state.wait_without_rest_worker(
            || Ok(()),
            || {
                during = state.try_begin_rest_worker().is_some();
                Ok(())
            },
        );
        let after = state.try_begin_rest_worker().is_some();
        drop(held);
        let released = state.try_begin_rest_worker().is_some();

        // Assert
        assert!(waited.is_ok());
        assert_eq!((during, after, released), (true, false, true));
    }

    /// Refs #2121.
    #[test]
    fn should_end_a_canceled_request_that_queues_for_a_worker() {
        // Arrange
        let state = state();
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _entered = tokio.enter();
        let held =
            RuntimeState::hold_rest_worker(state.try_begin_rest_worker().expect("a free worker"));
        let mut other = None;

        // Act
        let waited = state.wait_without_rest_worker(
            || Err(CassieError::QueryCanceled),
            || {
                other = state.try_begin_rest_worker();
                Ok(())
            },
        );
        drop(other);
        drop(held);

        // Assert
        assert!(matches!(waited, Err(CassieError::QueryCanceled)));
        assert!(state.try_begin_rest_worker().is_some());
    }
}
