//! Retain the listener's existing connection slot through each actual worker.
use std::cell::RefCell;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, OwnedSemaphorePermit};

use cassie_runtime::backend_wait::{BackendScope, BackendWait};
use cassie_runtime::CassieError;

/// A saturated password worker is waited for until shortly before the
/// handshake timeout, so the client still receives the capacity refusal.
pub(super) const PASSWORD_WORKER_ADMISSION_WAIT: Duration =
    super::PGWIRE_HANDSHAKE_TIMEOUT.saturating_sub(Duration::from_secs(1));

tokio::task_local! {
    static CONNECTION_LEASE: Arc<OwnedSemaphorePermit>;
    static CONNECTION_DRAIN: watch::Sender<()>;
    static HANDSHAKE_LEASE: RefCell<Option<Arc<OwnedSemaphorePermit>>>;
    static AUTH_LEASE: Arc<OwnedSemaphorePermit>;
    static BACKEND: RefCell<Option<Arc<BackendWait>>>;
}

pub(crate) async fn with_handshake_lease<T>(
    permit: OwnedSemaphorePermit,
    connection: impl Future<Output = T>,
) -> T {
    HANDSHAKE_LEASE
        .scope(RefCell::new(Some(Arc::new(permit))), connection)
        .await
}

/// Lets each worker of the connection show what it waits for.
pub(super) async fn with_backend<T>(connection: impl Future<Output = T>) -> T {
    BACKEND.scope(RefCell::new(None), connection).await
}

/// Names the backend of the connection, which has authenticated.
pub(super) fn set_backend(backend: Arc<BackendWait>) {
    let _ = BACKEND.try_with(|current| current.borrow_mut().replace(backend));
}

pub(super) async fn with_auth_lease<T>(
    permit: OwnedSemaphorePermit,
    operation: impl Future<Output = T>,
) -> T {
    AUTH_LEASE.scope(Arc::new(permit), operation).await
}

pub(super) async fn with_password_worker<T>(
    runtime: &crate::runtime::RuntimeState,
    peer_closed: impl Future<Output = ()>,
    operation: impl Future<Output = Result<T, CassieError>>,
) -> Result<Option<T>, CassieError> {
    let permit = if let Some(permit) = runtime.try_begin_password_auth() {
        Some(permit)
    } else if HANDSHAKE_LEASE
        .try_with(|lease| lease.borrow().is_some())
        .unwrap_or(false)
    {
        // Close observation belongs to the saturated wait. The caller also
        // keeps its existing handshake timeout and shutdown deadline.
        let deadline = tokio::time::Instant::now() + PASSWORD_WORKER_ADMISSION_WAIT;
        tokio::select! {
            biased;
            () = peer_closed => return Ok(None),
            permit = runtime.wait_for_password_auth_until(deadline) => permit,
        }
    } else {
        None
    };
    let permit = permit.ok_or_else(|| {
        CassieError::Execution("password authentication capacity exhausted".into())
    })?;
    with_auth_lease(permit, operation).await.map(Some)
}

pub(super) fn release_handshake() {
    let _ = HANDSHAKE_LEASE.try_with(|lease| lease.borrow_mut().take());
}

pub(crate) async fn with_connection_lease<T>(
    permit: OwnedSemaphorePermit,
    connection: impl Future<Output = T>,
) -> T {
    CONNECTION_LEASE
        .scope(Arc::new(permit), with_backend(connection))
        .await
}

pub(crate) async fn with_drained_connection_lease(
    permit: OwnedSemaphorePermit,
    connection: impl Future<Output = ()>,
) {
    let (workers, mut drained) = watch::channel(());
    CONNECTION_DRAIN
        .scope(workers, with_connection_lease(permit, connection))
        .await;
    // Timed-out or shutdown handshakes can stop awaiting an admitted worker.
    // The listener still owns its native work and cleanup through this lease.
    let _ = drained.changed().await;
}

fn current() -> Option<Arc<OwnedSemaphorePermit>> {
    CONNECTION_LEASE.try_with(Arc::clone).ok()
}

#[cfg(test)]
thread_local! {
    /// Workers that connections on this thread started, whatever their name.
    static SPAWNED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn spawned_for_test() -> u64 {
    SPAWNED.get()
}

pub(super) fn spawn_owned_blocking<T: Send + 'static>(
    operation: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    #[cfg(test)]
    SPAWNED.set(SPAWNED.get() + 1);
    // Capture on the async connection, never by reading task-local state on
    // the blocking thread. Lexical ownership covers unwinding as well.
    let lease = current();
    let drain = CONNECTION_DRAIN.try_with(Clone::clone).ok();
    let handshake = HANDSHAKE_LEASE
        .try_with(|lease| lease.borrow().clone())
        .ok()
        .flatten();
    let auth = AUTH_LEASE.try_with(Arc::clone).ok();
    let backend = BACKEND
        .try_with(|backend| backend.borrow().clone())
        .ok()
        .flatten();
    let operation = crate::trace_context::in_current_span(operation);
    tokio::task::spawn_blocking(move || {
        let _backend = backend.map(BackendScope::enter);
        let output = operation();
        drop(lease);
        drop(handshake);
        drop(auth);
        drop(drain);
        output
    })
}

/// Retains listener admission after the owning connection stops awaiting a job.
#[derive(Clone)]
pub(super) struct RetirementLease {
    runtime: tokio::runtime::Handle,
    _connection: Arc<OwnedSemaphorePermit>,
    _drain: watch::Sender<()>,
}

impl RetirementLease {
    pub(super) fn capture() -> Option<Self> {
        Some(Self {
            runtime: tokio::runtime::Handle::current(),
            _connection: current()?,
            _drain: CONNECTION_DRAIN.try_with(Clone::clone).ok()?,
        })
    }

    pub(super) fn retire(
        self,
        release: impl FnOnce() + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        #[cfg(all(test, feature = "scratch-held-write-test-hooks"))]
        let release = carry_scratch_probe_scope(release);
        let runtime = self.runtime.clone();
        runtime.spawn_blocking(move || {
            release();
            drop(self);
        })
    }
}

#[cfg(all(test, feature = "scratch-held-write-test-hooks"))]
fn carry_scratch_probe_scope<T>(
    operation: impl FnOnce() -> T + Send + 'static,
) -> impl FnOnce() -> T + Send + 'static {
    let scope = crate::app::transport::portal::held_scratch_test::worker_gate();
    move || scope.run(operation)
}

#[cfg(test)]
pub(super) fn current_admission_for_test() -> Option<std::sync::Weak<tokio::sync::Semaphore>> {
    current().map(|lease| Arc::downgrade(lease.semaphore()))
}

#[cfg(test)]
mod network_tests;
#[cfg(test)]
mod tests;
