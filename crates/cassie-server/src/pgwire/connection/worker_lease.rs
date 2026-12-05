//! Retain the listener's existing connection slot through each actual worker.
use std::cell::RefCell;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, OwnedSemaphorePermit};

const PASSWORD_WORKER_ADMISSION_WAIT: Duration = Duration::from_millis(250);

tokio::task_local! {
    static CONNECTION_LEASE: Arc<OwnedSemaphorePermit>;
    static CONNECTION_DRAIN: watch::Sender<()>;
    static HANDSHAKE_LEASE: RefCell<Option<Arc<OwnedSemaphorePermit>>>;
    static AUTH_LEASE: Arc<OwnedSemaphorePermit>;
}

pub(crate) async fn with_handshake_lease<T>(
    permit: OwnedSemaphorePermit,
    connection: impl Future<Output = T>,
) -> T {
    HANDSHAKE_LEASE
        .scope(RefCell::new(Some(Arc::new(permit))), connection)
        .await
}

pub(super) async fn with_auth_lease<T>(
    permit: OwnedSemaphorePermit,
    operation: impl Future<Output = T>,
) -> T {
    AUTH_LEASE.scope(Arc::new(permit), operation).await
}

pub(super) async fn reserve_password_worker(
    runtime: &crate::runtime::RuntimeState,
) -> Option<OwnedSemaphorePermit> {
    if let Some(permit) = runtime.try_begin_password_auth() {
        return Some(permit);
    }
    let admitted = HANDSHAKE_LEASE
        .try_with(|lease| lease.borrow().is_some())
        .unwrap_or(false);
    if !admitted {
        return None;
    }
    // The caller's existing handshake timeout and shutdown can end this wait.
    let deadline = tokio::time::Instant::now() + PASSWORD_WORKER_ADMISSION_WAIT;
    runtime.wait_for_password_auth_until(deadline).await
}

pub(super) fn release_handshake() {
    let _ = HANDSHAKE_LEASE.try_with(|lease| lease.borrow_mut().take());
}

pub(crate) async fn with_connection_lease<T>(
    permit: OwnedSemaphorePermit,
    connection: impl Future<Output = T>,
) -> T {
    CONNECTION_LEASE.scope(Arc::new(permit), connection).await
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

pub(super) fn spawn_owned_blocking<T: Send + 'static>(
    operation: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    // Capture on the async connection, never by reading task-local state on
    // the blocking thread. Lexical ownership covers unwinding as well.
    let lease = current();
    let drain = CONNECTION_DRAIN.try_with(Clone::clone).ok();
    let handshake = HANDSHAKE_LEASE
        .try_with(|lease| lease.borrow().clone())
        .ok()
        .flatten();
    let auth = AUTH_LEASE.try_with(Arc::clone).ok();
    tokio::task::spawn_blocking(move || {
        let output = operation();
        drop(lease);
        drop(handshake);
        drop(auth);
        drop(drain);
        output
    })
}

#[cfg(test)]
pub(super) fn current_admission_for_test() -> Option<std::sync::Weak<tokio::sync::Semaphore>> {
    current().map(|lease| Arc::downgrade(lease.semaphore()))
}

#[cfg(test)]
mod network_tests;
#[cfg(test)]
mod tests;
