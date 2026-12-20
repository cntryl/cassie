use super::pgwire_secret_key::{PgwireSecretKey, PGWIRE_SECRET_KEY_MIN_BYTES};
use super::{Arc, AtomicI32, HashMap, Mutex, Ordering, RuntimeState};
use cassie_runtime::controls::QueryCancellationHandle;

const FIRST_PROCESS_ID: i32 = 1_000;

#[derive(Debug)]
pub(super) struct PgwireBackendRegistry {
    next_process_id: AtomicI32,
    next_generation: std::sync::atomic::AtomicU64,
    entries: Mutex<HashMap<i32, RegisteredBackend>>,
}

#[derive(Debug, Clone)]
struct RegisteredBackend {
    generation: u64,
    secret_key: PgwireSecretKey,
    cancellation: Option<QueryCancellationHandle>,
    transport_disconnected: bool,
    aggregate_pause:
        Option<Arc<cassie_runtime::controls::test_pause::aggregate::QueryAggregateTestPause>>,
}

impl Default for PgwireBackendRegistry {
    fn default() -> Self {
        Self {
            next_process_id: AtomicI32::new(FIRST_PROCESS_ID),
            next_generation: std::sync::atomic::AtomicU64::new(1),
            entries: Mutex::new(HashMap::new()),
        }
    }
}

#[derive(Debug)]
#[doc(hidden)]
pub struct PgwireBackendRegistration {
    runtime: Arc<RuntimeState>,
    process_id: i32,
    secret_key: PgwireSecretKey,
    generation: u64,
}

impl PgwireBackendRegistration {
    #[must_use]
    #[doc(hidden)]
    pub const fn process_id(&self) -> i32 {
        self.process_id
    }

    #[must_use]
    #[doc(hidden)]
    pub const fn secret_key(&self) -> &PgwireSecretKey {
        &self.secret_key
    }

    /// # Panics
    ///
    /// Panics if the pgwire backend registry is poisoned.
    #[doc(hidden)]
    #[must_use]
    pub fn begin_query(&self) -> PgwireQueryCancellationGuard {
        self.begin_query_with_handle(QueryCancellationHandle::new(), true)
    }

    /// # Panics
    ///
    /// Panics if the pgwire backend registry is poisoned.
    #[doc(hidden)]
    #[must_use]
    pub fn resume_query(
        &self,
        _suspended: QueryCancellationHandle,
    ) -> PgwireQueryCancellationGuard {
        self.begin_query_with_handle(QueryCancellationHandle::new(), false)
    }

    /// Returns a notifier bound to this backend's transport and generation.
    #[doc(hidden)]
    pub fn transport_disconnect_notifier(&self) -> impl FnOnce() + Send + 'static {
        let runtime = Arc::clone(&self.runtime);
        let process_id = self.process_id;
        let generation = self.generation;
        move || {
            if let Some(backend) = runtime
                .pgwire_backends
                .entries
                .lock()
                .expect("pgwire backend registry")
                .get_mut(&process_id)
                .filter(|backend| backend.generation == generation)
            {
                backend.transport_disconnected = true;
                if let Some(cancellation) = &backend.cancellation {
                    cancellation.cancel();
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn clear_query(&self, cancellation: &QueryCancellationHandle) {
        if let Some(backend) = self
            .runtime
            .pgwire_backends
            .entries
            .lock()
            .expect("pgwire backend registry")
            .get_mut(&self.process_id)
            .filter(|backend| backend.generation == self.generation)
        {
            if backend
                .cancellation
                .as_ref()
                .is_some_and(|active| active.is_same_request(cancellation))
            {
                backend.cancellation = None;
            }
        }
    }

    fn begin_query_with_handle(
        &self,
        mut cancellation: QueryCancellationHandle,
        claim_pause: bool,
    ) -> PgwireQueryCancellationGuard {
        if let Some(backend) = self
            .runtime
            .pgwire_backends
            .entries
            .lock()
            .expect("pgwire backend registry")
            .get_mut(&self.process_id)
            .filter(|backend| backend.generation == self.generation)
        {
            if claim_pause
                && backend.aggregate_pause.as_ref().is_some_and(|pause| {
                    cancellation.attach_aggregate_test_pause(Arc::clone(pause))
                })
            {
                backend.aggregate_pause = None;
            }
            if backend.transport_disconnected {
                cancellation.cancel();
            }
            backend.cancellation = Some(cancellation.clone());
        }
        PgwireQueryCancellationGuard {
            runtime: Arc::clone(&self.runtime),
            process_id: self.process_id,
            generation: self.generation,
            cancellation,
        }
    }
}

#[doc(hidden)]
pub struct PgwireQueryCancellationGuard {
    runtime: Arc<RuntimeState>,
    process_id: i32,
    generation: u64,
    cancellation: QueryCancellationHandle,
}

impl PgwireQueryCancellationGuard {
    #[must_use]
    #[doc(hidden)]
    pub fn handle(&self) -> QueryCancellationHandle {
        self.cancellation.clone()
    }

    #[cfg(test)]
    #[doc(hidden)]
    #[must_use]
    pub fn suspend(self) -> QueryCancellationHandle {
        self.cancellation.clone()
    }
}

impl Drop for PgwireQueryCancellationGuard {
    fn drop(&mut self) {
        if let Some(backend) = self
            .runtime
            .pgwire_backends
            .entries
            .lock()
            .expect("pgwire backend registry")
            .get_mut(&self.process_id)
            .filter(|backend| backend.generation == self.generation)
        {
            backend.cancellation = None;
        }
    }
}

impl Drop for PgwireBackendRegistration {
    fn drop(&mut self) {
        self.runtime
            .unregister_pgwire_backend(self.process_id, self.generation);
    }
}

pub struct PgwireSessionGuard {
    runtime: Arc<RuntimeState>,
}

impl Drop for PgwireSessionGuard {
    fn drop(&mut self) {
        self.runtime.finish_pgwire_session();
    }
}

impl RuntimeState {
    /// Returns the active backend query's cancellation state for synchronized transport tests.
    ///
    /// # Panics
    /// Panics if the pgwire backend registry is poisoned.
    #[cfg(any(test, feature = "transport-test-hooks"))]
    #[doc(hidden)]
    #[must_use]
    pub fn pgwire_query_is_canceled_for_test(&self, process_id: i32) -> Option<bool> {
        self.pgwire_backends
            .entries
            .lock()
            .expect("pgwire backend registry")
            .get(&process_id)
            .and_then(|backend| backend.cancellation.as_ref())
            .map(QueryCancellationHandle::is_canceled)
    }

    /// # Panics
    ///
    /// Panics if the pgwire backend registry is poisoned.
    #[doc(hidden)]
    pub fn register_pgwire_backend(self: &Arc<Self>) -> PgwireBackendRegistration {
        self.register_pgwire_backend_with_key_length(PGWIRE_SECRET_KEY_MIN_BYTES)
    }

    /// Registers a backend whose cancel secret has `key_length` random bytes.
    ///
    /// # Panics
    ///
    /// Panics if the pgwire backend registry is poisoned or `key_length` is
    /// outside the range the wire protocol allows.
    #[doc(hidden)]
    pub fn register_pgwire_backend_with_key_length(
        self: &Arc<Self>,
        key_length: usize,
    ) -> PgwireBackendRegistration {
        let secret_key = PgwireSecretKey::generate(key_length);
        let registry = &self.pgwire_backends;
        let mut entries = registry.entries.lock().expect("pgwire backend registry");
        // Allocation holds the registry lock, so skipping live IDs and inserting is atomic.
        let process_id = loop {
            let candidate = registry.next_process_id.fetch_add(1, Ordering::Relaxed);
            if candidate < FIRST_PROCESS_ID {
                registry
                    .next_process_id
                    .store(FIRST_PROCESS_ID, Ordering::Relaxed);
                continue;
            }
            if !entries.contains_key(&candidate) {
                break candidate;
            }
        };
        let generation = registry.next_generation.fetch_add(1, Ordering::Relaxed);
        entries.insert(
            process_id,
            RegisteredBackend {
                generation,
                secret_key: secret_key.clone(),
                cancellation: None,
                transport_disconnected: false,
                aggregate_pause: None,
            },
        );
        drop(entries);
        PgwireBackendRegistration {
            runtime: Arc::clone(self),
            process_id,
            secret_key,
            generation,
        }
    }

    pub(super) fn pause_backend_after_aggregate_input(
        self: &Arc<Self>,
        process_id: i32,
        secret_key: &PgwireSecretKey,
    ) -> Result<
        (
            super::QueryAggregateTestPauseGuard,
            std::sync::mpsc::Receiver<()>,
            std::sync::mpsc::SyncSender<()>,
        ),
        cassie_runtime::CassieError,
    > {
        let mut entries = self
            .pgwire_backends
            .entries
            .lock()
            .expect("pgwire backend registry");
        let backend = entries
            .get_mut(&process_id)
            .filter(|backend| backend.secret_key == *secret_key)
            .ok_or_else(|| {
                cassie_runtime::CassieError::Execution("unknown pgwire backend".into())
            })?;
        if backend.aggregate_pause.is_some() {
            return Err(cassie_runtime::CassieError::Execution(
                "aggregate pause already pending".into(),
            ));
        }
        let (pause, selected, resume) =
            cassie_runtime::controls::test_pause::aggregate::QueryAggregateTestPause::new();
        let pause = Arc::new(pause);
        backend.aggregate_pause = Some(Arc::clone(&pause));
        Ok((
            super::QueryAggregateTestPauseGuard {
                runtime: Arc::downgrade(self),
                process_id,
                pause,
            },
            selected,
            resume,
        ))
    }

    pub(super) fn clear_backend_aggregate_pause(
        &self,
        process_id: i32,
        pause: &Arc<cassie_runtime::controls::test_pause::aggregate::QueryAggregateTestPause>,
    ) {
        if let Some(backend) = self
            .pgwire_backends
            .entries
            .lock()
            .expect("pgwire backend registry")
            .get_mut(&process_id)
        {
            let is_same = backend
                .aggregate_pause
                .as_ref()
                .is_some_and(|pending| Arc::ptr_eq(pending, pause));
            if is_same {
                backend.aggregate_pause = None;
            }
        }
    }

    /// # Panics
    ///
    /// Panics if the pgwire backend registry is poisoned.
    #[doc(hidden)]
    pub fn cancel_pgwire_backend(
        &self,
        process_id: i32,
        secret_key: impl Into<PgwireSecretKey>,
    ) -> bool {
        let secret_key = secret_key.into();
        let entries = self
            .pgwire_backends
            .entries
            .lock()
            .expect("pgwire backend registry");
        let Some(backend) = entries.get(&process_id) else {
            return false;
        };
        if backend.secret_key != secret_key {
            return false;
        }
        let Some(cancellation) = backend.cancellation.as_ref() else {
            return false;
        };
        cancellation.cancel();
        true
    }

    fn unregister_pgwire_backend(&self, process_id: i32, generation: u64) {
        let mut entries = self
            .pgwire_backends
            .entries
            .lock()
            .expect("pgwire backend registry");
        if entries
            .get(&process_id)
            .is_some_and(|backend| backend.generation == generation)
        {
            entries.remove(&process_id);
        }
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn begin_pgwire_session(self: &Arc<Self>) -> PgwireSessionGuard {
        {
            let mut metrics = self.metrics.lock().expect("runtime metrics");
            metrics.pgwire.active_sessions += 1;
            metrics.pgwire.sessions_started_total += 1;
        }

        PgwireSessionGuard {
            runtime: Arc::clone(self),
        }
    }

    fn finish_pgwire_session(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.pgwire.active_sessions = metrics.pgwire.active_sessions.saturating_sub(1);
        metrics.pgwire.sessions_finished_total += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn other_key(key: &PgwireSecretKey) -> PgwireSecretKey {
        let mut bytes = key.as_bytes().to_vec();
        bytes[0] ^= 1;
        PgwireSecretKey::from_bytes(&bytes).expect("same-length key")
    }

    use crate::config::CassieRuntimeLimits;
    use cassie_runtime::controls::QueryExecutionControls;
    use std::time::{Duration, Instant};

    #[test]
    fn should_attach_aggregate_pause_only_to_the_selected_instance_with_backend() {
        // Arrange
        let first = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let second = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let target = first.register_pgwire_backend();
        let sibling = first.register_pgwire_backend();
        let other = second.register_pgwire_backend();
        let (guard, selected, resume) = first
            .pause_backend_after_aggregate_input(target.process_id(), target.secret_key())
            .expect("arm target backend");

        // Act
        let bare = QueryCancellationHandle::new();
        let sibling_query = sibling.begin_query();
        let other_query = other.begin_query();
        let target_query = target.begin_query();
        drop(guard);
        let limits = CassieRuntimeLimits::default();
        for cancellation in [bare, sibling_query.handle(), other_query.handle()] {
            QueryExecutionControls::with_cancellation(&limits, Instant::now(), cancellation)
                .aggregate_input_retained()
                .expect("unrelated query does not pause");
        }
        let target_controls = QueryExecutionControls::with_cancellation(
            &limits,
            Instant::now(),
            target_query.handle(),
        );
        let worker = std::thread::spawn(move || target_controls.aggregate_input_retained());
        let reached = selected.recv_timeout(Duration::from_secs(1));
        resume.send(()).expect("resume target");

        // Assert
        reached.expect("selected backend reaches retained input");
        assert!(worker.join().expect("target worker").is_ok());
    }

    #[test]
    fn should_clear_only_the_unclaimed_backend_pause_when_its_guard_drops() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let target = runtime.register_pgwire_backend();
        let (guard, selected, _resume) = runtime
            .pause_backend_after_aggregate_input(target.process_id(), target.secret_key())
            .expect("arm target backend");

        // Act
        drop(guard);
        let query = target.begin_query();
        let controls = QueryExecutionControls::with_cancellation(
            &CassieRuntimeLimits::default(),
            Instant::now(),
            query.handle(),
        );

        // Assert
        assert!(controls.aggregate_input_retained().is_ok());
        assert!(matches!(
            selected.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn should_reject_wrong_backend_identity_with_duplicate_pending_pause() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let target = runtime.register_pgwire_backend();
        let wrong = other_key(target.secret_key());

        // Act
        let invalid = runtime.pause_backend_after_aggregate_input(target.process_id(), &wrong);
        let (guard, _selected, _resume) = runtime
            .pause_backend_after_aggregate_input(target.process_id(), target.secret_key())
            .expect("arm backend");
        let duplicate =
            runtime.pause_backend_after_aggregate_input(target.process_id(), target.secret_key());

        // Assert
        assert!(invalid.is_err());
        assert!(duplicate.is_err());
        drop(guard);
        assert!(runtime
            .pause_backend_after_aggregate_input(target.process_id(), target.secret_key())
            .is_ok());
    }

    #[test]
    fn should_release_unclaimed_pause_when_backend_unregisters() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let target = runtime.register_pgwire_backend();
        let process_id = target.process_id();
        let secret_key = target.secret_key().clone();
        let (guard, selected, _resume) = runtime
            .pause_backend_after_aggregate_input(process_id, &secret_key)
            .expect("arm backend");

        // Act
        drop(target);
        drop(guard);

        // Assert
        assert!(matches!(
            selected.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
        assert!(runtime
            .pause_backend_after_aggregate_input(process_id, &secret_key)
            .is_err());
    }

    #[test]
    fn should_keep_aggregate_with_sleep_pause_on_the_same_backend_query() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let target = runtime.register_pgwire_backend();
        let (_aggregate_guard, aggregate_reached, aggregate_resume) = runtime
            .pause_backend_after_aggregate_input(target.process_id(), target.secret_key())
            .expect("arm aggregate pause");
        let (_sleep_guard, sleep_reached, sleep_resume) =
            cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry();
        let query = target.begin_query();
        let controls = QueryExecutionControls::with_cancellation(
            &CassieRuntimeLimits::default(),
            Instant::now(),
            query.handle(),
        );
        let worker = std::thread::spawn(move || {
            controls.sleep_function_entered()?;
            controls.aggregate_input_retained()
        });

        // Act
        let sleep = sleep_reached.recv_timeout(Duration::from_secs(1));
        sleep_resume.send(()).expect("resume sleep boundary");
        let aggregate = aggregate_reached.recv_timeout(Duration::from_secs(1));
        aggregate_resume
            .send(())
            .expect("resume aggregate boundary");

        // Assert
        sleep.expect("sleep boundary reached");
        aggregate.expect("aggregate boundary reached on the same query");
        assert!(worker.join().expect("query worker").is_ok());
    }

    #[test]
    fn should_keep_claimed_pause_in_clones_when_old_guard_drops() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let target = runtime.register_pgwire_backend();
        let (old_guard, old_reached, old_resume) = runtime
            .pause_backend_after_aggregate_input(target.process_id(), target.secret_key())
            .expect("arm first pause");
        let old_query = target.begin_query();
        let old_handle = old_query.handle();
        let clone = old_handle.clone();
        let (new_guard, new_reached, new_resume) = runtime
            .pause_backend_after_aggregate_input(target.process_id(), target.secret_key())
            .expect("arm replacement pause");

        // Act
        drop(old_guard);
        let new_query = target.begin_query();
        drop(new_guard);
        let limits = CassieRuntimeLimits::default();
        let old_controls =
            QueryExecutionControls::with_cancellation(&limits, Instant::now(), clone);
        let old_worker = std::thread::spawn(move || {
            old_controls.aggregate_input_retained()?;
            old_controls.aggregate_input_retained()
        });
        let old_result = old_reached.recv_timeout(Duration::from_secs(1));
        old_resume.send(()).expect("resume first pause");
        let new_controls =
            QueryExecutionControls::with_cancellation(&limits, Instant::now(), new_query.handle());
        let new_worker = std::thread::spawn(move || new_controls.aggregate_input_retained());
        let new_result = new_reached.recv_timeout(Duration::from_secs(1));
        new_resume.send(()).expect("resume replacement pause");

        // Assert
        old_result.expect("claimed clone reaches the first pause");
        new_result.expect("dropping the old guard preserves the replacement");
        assert!(old_worker.join().expect("first worker").is_ok());
        assert!(new_worker.join().expect("replacement worker").is_ok());
    }

    #[test]
    fn should_leave_pending_pause_for_a_new_query_when_a_portal_resumes() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let target = runtime.register_pgwire_backend();
        let suspended = target.begin_query().suspend();
        let (_guard, selected, resume) = runtime
            .pause_backend_after_aggregate_input(target.process_id(), target.secret_key())
            .expect("arm backend");

        // Act
        let resumed = target.resume_query(suspended);
        let limits = CassieRuntimeLimits::default();
        let resumed_controls =
            QueryExecutionControls::with_cancellation(&limits, Instant::now(), resumed.handle());
        let resumed_result = resumed_controls.aggregate_input_retained();
        let query = target.begin_query();
        let controls =
            QueryExecutionControls::with_cancellation(&limits, Instant::now(), query.handle());
        let worker = std::thread::spawn(move || controls.aggregate_input_retained());
        let reached = selected.recv_timeout(Duration::from_secs(1));
        resume.send(()).expect("resume new query");

        // Assert
        assert!(resumed_result.is_ok());
        reached.expect("new query claims the pending pause");
        assert!(worker.join().expect("worker").is_ok());
    }

    #[test]
    fn should_ignore_cancel_for_suspended_portal_before_resume() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let registration = runtime.register_pgwire_backend();
        let suspended = registration.begin_query().suspend();

        // Act
        let idle_canceled =
            runtime.cancel_pgwire_backend(registration.process_id(), registration.secret_key());

        // Assert
        assert!(!idle_canceled, "suspended execution is no longer active");
        drop(suspended);
    }

    #[test]
    fn should_replace_canceled_portal_with_fresh_query_generation() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let registration = runtime.register_pgwire_backend();
        let suspended = registration.begin_query().suspend();

        // Act
        let resumed = registration.resume_query(suspended);
        let resumed_handle = resumed.handle();
        let active_canceled =
            runtime.cancel_pgwire_backend(registration.process_id(), registration.secret_key());
        let next = registration.resume_query(resumed.suspend());

        // Assert
        assert!(active_canceled, "the current execution remains cancelable");
        assert!(resumed_handle.is_canceled());
        assert!(
            !next.handle().is_canceled(),
            "a prior execution cancellation must not carry into the next generation"
        );
    }

    #[test]
    fn should_cancel_query_registered_after_its_transport_disconnects() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let disconnected = runtime.register_pgwire_backend();
        let connected = runtime.register_pgwire_backend();
        let notify_disconnect = disconnected.transport_disconnect_notifier();

        // Act
        notify_disconnect();
        let late_query = disconnected.begin_query();
        let other_query = connected.begin_query();

        // Assert
        assert!(late_query.handle().is_canceled());
        assert!(!other_query.handle().is_canceled());
    }

    #[test]
    fn should_ignore_wrong_pgwire_cancel_secret() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let registration = runtime.register_pgwire_backend();
        let query = registration.begin_query();
        let cancellation = query.handle();
        let wrong_secret = other_key(registration.secret_key());

        // Act
        let canceled = runtime.cancel_pgwire_backend(registration.process_id(), wrong_secret);

        // Assert
        assert!(!canceled);
        assert!(!cancellation.is_canceled());
    }

    #[test]
    fn should_not_overwrite_live_backend_when_process_id_counter_reuses_it() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let first = runtime.register_pgwire_backend();
        let live_id = first.process_id();
        runtime
            .pgwire_backends
            .next_process_id
            .store(live_id, Ordering::Relaxed);

        // Act
        let second = runtime.register_pgwire_backend();

        // Assert
        assert_ne!(second.process_id(), live_id);
        let first_query = first.begin_query();
        let second_query = second.begin_query();
        assert!(runtime.cancel_pgwire_backend(live_id, first.secret_key()));
        assert!(first_query.handle().is_canceled());
        assert!(!second_query.handle().is_canceled());
    }

    #[test]
    fn should_skip_non_positive_process_ids_after_counter_wrap() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        runtime
            .pgwire_backends
            .next_process_id
            .store(i32::MAX, Ordering::Relaxed);

        // Act
        let last = runtime.register_pgwire_backend();
        let wrapped = runtime.register_pgwire_backend();

        // Assert
        assert_eq!(last.process_id(), i32::MAX);
        assert_eq!(wrapped.process_id(), FIRST_PROCESS_ID);
    }

    #[test]
    fn should_ignore_stale_registration_cleanup_for_a_replacement_entry() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let stale = runtime.register_pgwire_backend();
        let stale_query = stale.begin_query();
        let stale_handle = stale_query.handle();
        let process_id = stale.process_id();
        let stale_secret = stale.secret_key().clone();
        // Simulate a registry that handed out the same ID to a replacement.
        let replacement_generation = stale.generation + 1;
        let replacement_secret = other_key(stale.secret_key());
        let replacement_handle = QueryCancellationHandle::new();
        runtime
            .pgwire_backends
            .entries
            .lock()
            .expect("pgwire backend registry")
            .insert(
                process_id,
                RegisteredBackend {
                    generation: replacement_generation,
                    secret_key: replacement_secret.clone(),
                    cancellation: Some(replacement_handle.clone()),
                    transport_disconnected: false,
                    aggregate_pause: None,
                },
            );

        // Act
        stale.clear_query(&replacement_handle);
        drop(stale);

        // Assert
        assert!(!stale_handle.is_canceled());
        assert!(!runtime.cancel_pgwire_backend(process_id, &stale_secret));
        assert!(!replacement_handle.is_canceled());
        assert!(runtime.cancel_pgwire_backend(process_id, &replacement_secret));
        assert!(replacement_handle.is_canceled());
    }

    #[test]
    fn should_ignore_stale_query_guard_cleanup_for_a_replacement_entry() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let stale = runtime.register_pgwire_backend();
        let stale_query = stale.begin_query();
        let stale_handle = stale_query.handle();
        let process_id = stale.process_id();
        let stale_secret = stale.secret_key().clone();
        // Simulate a registry that handed out the same ID to a replacement.
        let replacement_generation = stale.generation + 1;
        let replacement_secret = other_key(stale.secret_key());
        let replacement_handle = QueryCancellationHandle::new();
        runtime
            .pgwire_backends
            .entries
            .lock()
            .expect("pgwire backend registry")
            .insert(
                process_id,
                RegisteredBackend {
                    generation: replacement_generation,
                    secret_key: replacement_secret.clone(),
                    cancellation: Some(replacement_handle.clone()),
                    transport_disconnected: false,
                    aggregate_pause: None,
                },
            );

        // Act
        drop(stale_query);

        // Assert
        assert!(!stale_handle.is_canceled());
        assert!(!runtime.cancel_pgwire_backend(process_id, &stale_secret));
        assert!(!replacement_handle.is_canceled());
        assert!(runtime.cancel_pgwire_backend(process_id, &replacement_secret));
        assert!(replacement_handle.is_canceled());
    }

    #[test]
    fn should_not_cancel_replacement_with_stale_secret_key() {
        // Arrange
        let runtime = Arc::new(RuntimeState::new(CassieRuntimeLimits::default()).unwrap());
        let stale = runtime.register_pgwire_backend();
        let stale_secret = stale.secret_key().clone();
        let process_id = stale.process_id();
        drop(stale);
        runtime
            .pgwire_backends
            .next_process_id
            .store(process_id, Ordering::Relaxed);
        let replacement = runtime.register_pgwire_backend();
        let replacement_query = replacement.begin_query();

        // Act
        let stale_result = runtime.cancel_pgwire_backend(process_id, &stale_secret);
        let matching_result =
            runtime.cancel_pgwire_backend(replacement.process_id(), replacement.secret_key());

        // Assert
        assert_eq!(replacement.process_id(), process_id);
        assert!(!stale_result || stale_secret == *replacement.secret_key());
        assert!(matching_result);
        assert!(replacement_query.handle().is_canceled());
    }
}
