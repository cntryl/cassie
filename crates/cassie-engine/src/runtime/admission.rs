use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::RuntimeState;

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
        let limit = self.limits.max_query_workers.max(1) as u64;
        let mut active = self.active_query_permits.load(Ordering::SeqCst);
        loop {
            if active >= limit {
                let mut metrics = self.metrics.lock().expect("runtime metrics");
                metrics.runtime.query_admission_rejections += 1;
                return None;
            }
            match self.active_query_permits.compare_exchange_weak(
                active,
                active + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(observed) => active = observed,
            }
        }

        let schema_epoch = self.schema_epoch();
        self.schema_epochs.begin(schema_epoch);
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.runtime.running_queries += 1;
        metrics.runtime.query_admission_permits += 1;
        drop(metrics);
        Some(super::RunningQueryGuard {
            runtime: Arc::clone(self),
            schema_epoch,
            admission_tracked: true,
        })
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
