use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

#[cfg(feature = "transport-test-hooks")]
use super::pgwire_admission_probe::{AdmissionSample, ObservedRequest};
use super::RuntimeState;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use std::time::Instant;

/// The statement controls and its pre-worker admission outcome travel together.
#[doc(hidden)]
pub struct PgwireQueryAdmission {
    pub(crate) runtime: Weak<RuntimeState>,
    pub(crate) cancellation: QueryCancellationHandle,
    pub(crate) started: Instant,
    pub(crate) controls: QueryExecutionControls,
    pub(crate) worker: PgwireWorkerAdmission,
    #[cfg(feature = "transport-test-hooks")]
    pub(crate) observed: Option<Box<ObservedRequest>>,
}

impl PgwireQueryAdmission {
    /// Request measured intervals for this admitted statement only.
    #[doc(hidden)]
    pub fn observe_phases(&self) {
        self.controls.statement_work().observe_phases();
    }

    /// Enable source observations on a statement admitted for a sampled trace.
    #[doc(hidden)]
    pub fn observe_source_reads(&self) {
        self.controls.statement_work().observe_source_reads();
    }
}

pub(crate) enum PgwireWorkerAdmission {
    Reserved(QueryWorkerPermit),
    CompleteTransaction,
    Refused(CassieError),
}

/// Holds shared execution capacity before the blocking worker takes ownership.
/// It does not enter the schema epoch until SQL execution starts.
pub(crate) struct QueryWorkerPermit(Arc<RuntimeState>);

impl QueryWorkerPermit {
    /// Owns a worker that `runtime` already counts as active.
    pub(super) fn of_active_worker(runtime: Arc<RuntimeState>) -> Self {
        Self(runtime)
    }

    pub(super) fn belongs_to(&self, runtime: &Arc<RuntimeState>) -> bool {
        Arc::ptr_eq(&self.0, runtime)
    }
}

impl Drop for QueryWorkerPermit {
    fn drop(&mut self) {
        self.0.release_query_worker();
    }
}

pub struct OverflowGuard {
    runtime: Arc<RuntimeState>,
    pgwire: bool,
}

impl Drop for OverflowGuard {
    fn drop(&mut self) {
        let active = if self.pgwire {
            &self.runtime.pgwire_overflow_connections
        } else {
            &self.runtime.rest_overflow_connections
        };
        active.fetch_sub(1, Ordering::AcqRel);
    }
}

impl RuntimeState {
    #[must_use]
    pub fn begin_overflow(self: &Arc<Self>, pgwire: bool) -> OverflowGuard {
        let active = if pgwire {
            &self.pgwire_overflow_connections
        } else {
            &self.rest_overflow_connections
        };
        active.fetch_add(1, Ordering::AcqRel);
        OverflowGuard {
            runtime: Arc::clone(self),
            pgwire,
        }
    }
    /// Reserves a shared password-authentication worker without waiting.
    ///
    /// # Panics
    /// Panics if the runtime metrics mutex is poisoned.
    #[must_use]
    pub fn try_begin_password_auth(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let permit = Arc::clone(&self.password_auth_workers)
            .try_acquire_owned()
            .ok();
        self.record_pgwire_admission(if permit.is_some() {
            "password_worker_admitted"
        } else {
            "password_worker_saturated"
        });
        permit
    }

    /// Waits for the shared password worker after an admitted handshake found it busy.
    ///
    /// # Panics
    /// Panics if the runtime metrics mutex is poisoned.
    #[doc(hidden)]
    pub async fn wait_for_password_auth_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let queued = Arc::clone(&self.password_auth_workers).acquire_owned();
        let permit = tokio::time::timeout_at(deadline, queued).await.ok()?.ok()?;
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        self.record_pgwire_admission("password_worker_admitted");
        Some(permit)
    }

    /// Reserves a shared REST blocking worker without waiting.
    ///
    /// # Panics
    /// Panics if the runtime metrics mutex is poisoned.
    #[must_use]
    pub fn try_begin_rest_worker(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let permit = Arc::clone(&self.rest_blocking_workers)
            .try_acquire_owned()
            .ok();
        self.record_rest_admission(if permit.is_some() {
            "worker_admitted"
        } else {
            "worker_saturated"
        });
        permit
    }

    /// # Panics
    /// Panics if the runtime metrics mutex is poisoned.
    pub fn record_pgwire_admission(&self, event: &'static str) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        *metrics
            .pgwire
            .admission_events_total
            .entry(event.to_owned())
            .or_default() += 1;
    }

    /// # Panics
    /// Panics if the runtime metrics mutex is poisoned.
    pub fn record_rest_admission(&self, event: &'static str) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        *metrics
            .rest
            .admission_events_total
            .entry(event.to_owned())
            .or_default() += 1;
    }

    /// Attempts to reserve one local query-worker permit.
    ///
    /// # Panics
    ///
    /// Panics if the runtime metrics mutex is poisoned.
    pub fn try_begin_running_query(self: &Arc<Self>) -> Option<super::RunningQueryGuard> {
        let Some(permit) = self.try_reserve_query_worker() else {
            self.record_query_admission_rejection();
            return None;
        };
        Some(self.begin_reserved_query(permit))
    }

    pub(crate) fn try_reserve_query_worker(self: &Arc<Self>) -> Option<QueryWorkerPermit> {
        self.try_reserve_query_worker_within(0)
    }

    /// Reserves a worker for a read of the server's activity. One such read
    /// runs beside a full set of workers.
    pub(crate) fn try_reserve_activity_reader(self: &Arc<Self>) -> Option<QueryWorkerPermit> {
        self.try_reserve_query_worker_within(1)
    }

    fn try_reserve_query_worker_within(self: &Arc<Self>, extra: u64) -> Option<QueryWorkerPermit> {
        let limit = self.limits.max_query_workers.max(1) as u64 + extra;
        let mut active = self.active_query_permits.load(Ordering::SeqCst);
        loop {
            if active >= limit {
                return None;
            }
            match self.active_query_permits.compare_exchange_weak(
                active,
                active + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return Some(QueryWorkerPermit(Arc::clone(self))),
                Err(observed) => active = observed,
            }
        }
    }

    /// Waits for a worker until the statement's own deadline or cancellation.
    /// A statement without a deadline waits until a worker frees or it is
    /// canceled; the waiting connections are bounded by the connection cap.
    pub(crate) async fn reserve_pgwire_query_worker(
        self: &Arc<Self>,
        controls: &QueryExecutionControls,
        cancellation: &QueryCancellationHandle,
    ) -> Result<Option<QueryWorkerPermit>, CassieError> {
        self.reserve_pgwire_query_worker_observed(
            controls,
            cancellation,
            #[cfg(feature = "transport-test-hooks")]
            None,
        )
        .await
    }

    pub(crate) async fn reserve_pgwire_query_worker_observed(
        self: &Arc<Self>,
        controls: &QueryExecutionControls,
        cancellation: &QueryCancellationHandle,
        #[cfg(feature = "transport-test-hooks")] observed: Option<&mut ObservedRequest>,
    ) -> Result<Option<QueryWorkerPermit>, CassieError> {
        controls.check_interruption()?;
        let deadline = async {
            match controls.deadline {
                Some(deadline) => {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                }
                None => std::future::pending().await,
            }
        };
        #[cfg(feature = "replay-benchmark-observation")]
        let observe_wait = true;
        #[cfg(all(
            feature = "transport-test-hooks",
            not(feature = "replay-benchmark-observation")
        ))]
        let observe_wait = observed.is_some();
        #[cfg(any(
            feature = "transport-test-hooks",
            feature = "replay-benchmark-observation"
        ))]
        let mut queued_at = None;
        #[cfg(any(
            feature = "transport-test-hooks",
            feature = "replay-benchmark-observation"
        ))]
        let mut rewaits = 0_u64;
        let ready = async {
            let mut queued = None;
            loop {
                let released = self.query_permit_released.notified();
                tokio::pin!(released);
                // Register before rechecking the shared cap so a release in
                // between the failed acquisition and await cannot be lost.
                released.as_mut().enable();
                if let Some(permit) = self.try_reserve_query_worker() {
                    return Some(permit);
                }
                #[cfg(any(
                    feature = "transport-test-hooks",
                    feature = "replay-benchmark-observation"
                ))]
                if observe_wait {
                    if queued.is_none() {
                        queued_at = Some(tokio::time::Instant::now());
                    } else {
                        rewaits = rewaits.saturating_add(1);
                    }
                }
                if queued.is_none() {
                    queued = Some(self.worker_returns.queue_new_statement());
                }
                released.await;
            }
        };
        let permit = tokio::select! {
            biased;
            () = cancellation.wait_canceled() => None,
            () = deadline => None,
            permit = ready => permit,
        };
        let outcome = controls.check_interruption().map(|()| permit);
        #[cfg(any(
            feature = "transport-test-hooks",
            feature = "replay-benchmark-observation"
        ))]
        let queued_for = queued_at.map(|start| start.elapsed());
        #[cfg(feature = "transport-test-hooks")]
        if let (Some(request), Ok(Some(_))) = (observed, &outcome) {
            request.admitted(AdmissionSample {
                queued: queued_for.is_some(),
                wait_ns: queued_for.unwrap_or_default().as_nanos(),
                rewaits,
            });
        }
        #[cfg(feature = "replay-benchmark-observation")]
        self.record_pgwire_query_admission(queued_for, rewaits, &outcome);
        outcome
    }

    pub(crate) fn record_query_admission_rejection(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.runtime.query_admission_rejections += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::RuntimeState;
    use crate::config::CassieRuntimeLimits;
    use std::sync::Arc;

    #[test]
    fn should_enforce_per_runtime_worker_limits() {
        // Arrange
        let runtime = RuntimeState::new(CassieRuntimeLimits {
            max_password_auth_workers: 1,
            rest_max_blocking_workers: 1,
            ..CassieRuntimeLimits::default()
        })
        .unwrap();

        // Act
        let password = runtime.try_begin_password_auth().expect("password permit");
        let rest = runtime.try_begin_rest_worker().expect("REST permit");
        let password_rejected = runtime.try_begin_password_auth();
        let rest_rejected = runtime.try_begin_rest_worker();
        let active = runtime.snapshot();
        drop(password);
        drop(rest);

        // Assert
        assert!(password_rejected.is_none());
        assert!(rest_rejected.is_none());
        assert_eq!(active.pgwire.active_password_auth_workers, 1);
        assert_eq!(active.rest.active_blocking_workers, 1);
        assert_eq!(
            active
                .pgwire
                .admission_events_total
                .get("password_worker_saturated"),
            Some(&1)
        );
        assert_eq!(
            active.rest.admission_events_total.get("worker_saturated"),
            Some(&1)
        );
        assert!(runtime.try_begin_password_auth().is_some());
        assert!(runtime.try_begin_rest_worker().is_some());
    }

    #[test]
    fn should_release_query_admission_permit_after_drop() {
        // Arrange
        let limits = CassieRuntimeLimits {
            max_query_workers: 1,
            ..CassieRuntimeLimits::default()
        };
        let runtime = Arc::new(RuntimeState::new(limits).unwrap());

        // Act
        let first = runtime.try_begin_running_query();
        let rejected = runtime.try_begin_running_query();
        drop(first);
        let after_release = runtime.try_begin_running_query();
        let metrics = runtime.snapshot();

        // Assert
        assert!(rejected.is_none());
        assert!(after_release.is_some());
        assert_eq!(metrics.runtime.query_admission_rejections, 1);
        assert_eq!(metrics.runtime.query_admission_permits, 2);
    }

    #[test]
    fn should_reject_the_next_query_given_the_worker_cap_is_exhausted() {
        // Arrange
        let runtime = Arc::new(
            RuntimeState::new(CassieRuntimeLimits {
                max_query_workers: 1,
                ..CassieRuntimeLimits::default()
            })
            .unwrap(),
        );
        let active = runtime.try_begin_running_query().expect("first permit");

        // Act
        let rejected = runtime.try_begin_running_query();

        // Assert
        assert!(rejected.is_none());
        drop(active);
    }

    #[test]
    fn should_release_query_worker_admission_after_cancellation() {
        // Arrange
        let runtime = Arc::new(
            RuntimeState::new(CassieRuntimeLimits {
                max_query_workers: 1,
                ..CassieRuntimeLimits::default()
            })
            .unwrap(),
        );
        let canceled = runtime.try_begin_running_query().expect("active query");

        // Act
        drop(canceled);
        let replacement = runtime.try_begin_running_query();

        // Assert
        assert!(replacement.is_some());
    }

    #[test]
    fn should_wake_the_remaining_query_waiter_after_cancellation() {
        use std::future::{poll_fn, Future};
        use std::pin::pin;
        use std::task::Poll;
        use std::time::Instant;

        use cassie_runtime::controls::QueryCancellationHandle;
        use cassie_runtime::controls::QueryExecutionControls;
        use cassie_runtime::CassieError;

        // Arrange
        let limits = CassieRuntimeLimits {
            max_query_workers: 1,
            ..CassieRuntimeLimits::default()
        };
        let runtime = Arc::new(RuntimeState::new(limits.clone()).expect("query runtime"));
        let held = runtime.try_begin_running_query().expect("sole worker");
        let canceled = QueryCancellationHandle::new();
        let surviving = QueryCancellationHandle::new();
        let started = Instant::now();
        let canceled_controls =
            QueryExecutionControls::with_cancellation(&limits, started, canceled.clone());
        let surviving_controls =
            QueryExecutionControls::with_cancellation(&limits, started, surviving.clone());

        // Act
        let (canceled_result, reserved) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("async runtime")
            .block_on(async {
                let mut first =
                    pin!(runtime.reserve_pgwire_query_worker(&canceled_controls, &canceled));
                let mut second =
                    pin!(runtime.reserve_pgwire_query_worker(&surviving_controls, &surviving));
                assert!(poll_fn(|cx| Poll::Ready(first.as_mut().poll(cx)))
                    .await
                    .is_pending());
                assert!(poll_fn(|cx| Poll::Ready(second.as_mut().poll(cx)))
                    .await
                    .is_pending());
                canceled.cancel();
                drop(held);
                (first.await, second.await.expect("uncanceled waiter"))
            });
        let prepared = runtime.snapshot().runtime.running_queries;
        let running = runtime.begin_reserved_query(reserved.expect("surviving reservation"));
        let active = runtime.snapshot().runtime.running_queries;
        drop(running);

        // Assert
        assert!(matches!(canceled_result, Err(CassieError::QueryCanceled)));
        assert_eq!(
            prepared, 0,
            "reserve capacity before entering the schema epoch"
        );
        assert_eq!(active, 1);
        assert!(runtime.try_begin_running_query().is_some());
    }

    /// Refs #1874.
    #[test]
    fn should_keep_worker_capacity_available_after_admission_is_dropped() {
        use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
        use std::future::{poll_fn, Future};
        use std::pin::pin;
        use std::task::Poll;
        use std::time::{Duration, Instant};

        // Arrange
        let limits = CassieRuntimeLimits {
            max_query_workers: 1,
            query_timeout_ms: 0,
            ..CassieRuntimeLimits::default()
        };
        let runtime = Arc::new(RuntimeState::new(limits.clone()).expect("query runtime"));
        let held = runtime.try_begin_running_query().expect("sole worker");
        let abandoned = QueryCancellationHandle::new();
        let healthy = QueryCancellationHandle::new();
        let controls =
            QueryExecutionControls::with_cancellation(&limits, Instant::now(), abandoned.clone());
        let healthy_controls =
            QueryExecutionControls::with_cancellation(&limits, Instant::now(), healthy.clone());
        let hang_guard = Duration::from_secs(5);
        let async_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("async runtime");

        // Act
        let (unstarted, capped, synchronous, asynchronous, released) =
            async_runtime.block_on(async {
                let grant = {
                    let mut waiter =
                        pin!(runtime.reserve_pgwire_query_worker(&controls, &abandoned));
                    assert!(poll_fn(|cx| Poll::Ready(waiter.as_mut().poll(cx)))
                        .await
                        .is_pending());
                    let (queued, waiting) = tokio::sync::oneshot::channel();
                    let shared = Arc::clone(&runtime);
                    let peer = tokio::spawn(async move {
                        let mut peer =
                            pin!(shared.reserve_pgwire_query_worker(&healthy_controls, &healthy));
                        assert!(poll_fn(|cx| Poll::Ready(peer.as_mut().poll(cx)))
                            .await
                            .is_pending());
                        queued.send(()).expect("notify after the peer queues");
                        peer.await
                    });
                    waiting.await.expect("peer queued");
                    peer
                };
                // The first future was actually dropped while it was still
                // pending. Only the release can wake the healthy task.
                drop(held);
                let bare = tokio::time::timeout(hang_guard, grant)
                    .await
                    .expect("wake healthy waiter")
                    .expect("join healthy task")
                    .expect("reserve for healthy waiter")
                    .expect("bare worker grant");
                let unstarted = runtime.snapshot().runtime.running_queries;
                let capped = runtime.try_reserve_query_worker().is_none();
                drop(bare);

                let sync = runtime
                    .try_begin_running_query()
                    .expect("restored sync capacity");
                let synchronous = runtime.snapshot().runtime.running_queries;
                drop(sync);
                let recovered = tokio::time::timeout(
                    hang_guard,
                    runtime.reserve_pgwire_query_worker(&controls, &abandoned),
                )
                .await
                .expect("async capacity becomes available")
                .expect("restored async capacity")
                .expect("restored async permit");
                let running = runtime.begin_reserved_query(recovered);
                let asynchronous = runtime.snapshot().runtime.running_queries;
                drop(running);
                let released = runtime.snapshot().runtime.running_queries;
                (unstarted, capped, synchronous, asynchronous, released)
            });

        // Assert
        assert_eq!(
            unstarted, 0,
            "a bare grant has not entered the schema epoch"
        );
        assert!(capped, "the bare grant owns the only capacity slot");
        assert_eq!(synchronous, 1);
        assert_eq!(asynchronous, 1);
        assert_eq!(released, 0);
        assert!(runtime.try_begin_running_query().is_some());
    }

    /// Refs #1874
    #[cfg(feature = "replay-benchmark-observation")]
    #[test]
    fn should_count_rewaits_after_a_released_worker_is_taken() {
        use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
        use std::future::{poll_fn, Future};
        use std::pin::pin;
        use std::task::Poll;
        use std::time::{Duration, Instant};

        // Arrange
        let limits = CassieRuntimeLimits {
            max_query_workers: 1,
            ..CassieRuntimeLimits::default()
        };
        let runtime = Arc::new(RuntimeState::new(limits.clone()).expect("query runtime"));
        let held = runtime.try_begin_running_query().expect("sole worker");
        let cancellation = QueryCancellationHandle::new();
        let controls = QueryExecutionControls::with_cancellation(
            &limits,
            Instant::now(),
            cancellation.clone(),
        );

        // Act
        let reserved = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("async runtime")
            .block_on(async {
                let mut waiter =
                    pin!(runtime.reserve_pgwire_query_worker(&controls, &cancellation));
                assert!(poll_fn(|cx| Poll::Ready(waiter.as_mut().poll(cx)))
                    .await
                    .is_pending());
                drop(held);
                let competitor = runtime
                    .try_begin_running_query()
                    .expect("worker taken first");
                assert!(poll_fn(|cx| Poll::Ready(waiter.as_mut().poll(cx)))
                    .await
                    .is_pending());
                drop(competitor);
                tokio::time::timeout(Duration::from_secs(5), waiter)
                    .await
                    .expect("worker becomes available")
                    .expect("admission succeeds")
            });
        let observed = runtime.snapshot().pgwire.query_worker_admission;

        // Assert
        assert!(reserved.is_some());
        assert_eq!(observed.queued_grants, 1);
        assert_eq!(observed.queued_rewaits, 1);
    }

    /// Refs #1874.
    #[test]
    fn should_return_capacity_to_a_queued_peer_after_assignment_is_canceled() {
        use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
        use std::future::{poll_fn, Future};
        use std::pin::pin;
        use std::task::Poll;
        use std::time::{Duration, Instant};

        // Arrange
        let limits = CassieRuntimeLimits {
            max_query_workers: 1,
            query_timeout_ms: 0,
            ..CassieRuntimeLimits::default()
        };
        let runtime = Arc::new(RuntimeState::new(limits.clone()).expect("query runtime"));
        let owner = runtime.try_begin_running_query().expect("sole worker");
        let canceled = QueryCancellationHandle::new();
        let peer = QueryCancellationHandle::new();
        let first =
            QueryExecutionControls::with_cancellation(&limits, Instant::now(), canceled.clone());
        let second =
            QueryExecutionControls::with_cancellation(&limits, Instant::now(), peer.clone());
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");

        // Act
        let granted = executor.block_on(async {
            let mut waiter = pin!(runtime.reserve_pgwire_query_worker(&first, &canceled));
            let mut survivor = pin!(runtime.reserve_pgwire_query_worker(&second, &peer));
            assert!(poll_fn(|cx| Poll::Ready(waiter.as_mut().poll(cx)))
                .await
                .is_pending());
            assert!(poll_fn(|cx| Poll::Ready(survivor.as_mut().poll(cx)))
                .await
                .is_pending());
            assert_eq!(runtime.queued_statement_count(), 2);
            drop(owner);
            let assigned = waiter.await.expect("first outcome").expect("first grant");
            canceled.cancel();
            assert!(first.check_interruption().is_err());
            assert!(poll_fn(|cx| Poll::Ready(survivor.as_mut().poll(cx)))
                .await
                .is_pending());
            drop(assigned);
            tokio::time::timeout(Duration::from_secs(5), survivor)
                .await
                .expect("peer hang guard")
                .expect("second outcome")
                .expect("second grant")
        });

        // Assert
        assert_eq!(runtime.queued_statement_count(), 0);
        assert!(runtime.try_begin_running_query().is_none());
        drop(granted);
        assert!(runtime.try_begin_running_query().is_some());
    }

    #[test]
    fn should_end_a_worker_wait_at_the_query_deadline() {
        use std::time::Instant;

        use cassie_runtime::controls::QueryCancellationHandle;
        use cassie_runtime::controls::QueryExecutionControls;
        use cassie_runtime::CassieError;

        // Arrange
        let limits = CassieRuntimeLimits {
            max_query_workers: 1,
            ..CassieRuntimeLimits::default()
        };
        let runtime = Arc::new(RuntimeState::new(limits.clone()).expect("query runtime"));
        let held = runtime.try_begin_running_query().expect("sole worker");
        let cancellation = QueryCancellationHandle::new();
        let now = Instant::now();
        let mut controls =
            QueryExecutionControls::with_cancellation(&limits, now, cancellation.clone());
        controls.deadline = Some(now);

        // Act
        let query = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("async runtime")
            .block_on(runtime.reserve_pgwire_query_worker(&controls, &cancellation));
        drop(held);

        // Assert
        assert!(matches!(query, Err(CassieError::DeadlineExceeded)));
        assert!(runtime.try_begin_running_query().is_some());
    }

    #[test]
    fn should_release_query_worker_admission_after_panic() {
        // Arrange
        let runtime = Arc::new(
            RuntimeState::new(CassieRuntimeLimits {
                max_query_workers: 1,
                ..CassieRuntimeLimits::default()
            })
            .unwrap(),
        );
        let worker_runtime = Arc::clone(&runtime);

        // Act
        let panicked = std::thread::spawn(move || {
            let _guard = worker_runtime
                .try_begin_running_query()
                .expect("worker permit");
            panic!("injected query worker panic");
        })
        .join();
        let replacement = runtime.try_begin_running_query();

        // Assert
        assert!(panicked.is_err());
        assert!(replacement.is_some());
    }
}
