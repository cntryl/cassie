use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use uuid::Uuid;

use cassie_runtime::controls::QueryCancellationHandle;

const COMPLETED_OPERATION_LIMIT: usize = 1_024;

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));

#[derive(Default)]
struct Registry {
    active: HashMap<Uuid, Arc<Operation>>,
    completed: VecDeque<(Uuid, String)>,
}

struct Operation {
    owner: String,
    cancellation: QueryCancellationHandle,
    completed: Arc<Notify>,
}

pub(crate) struct Registration {
    id: Uuid,
    operation: Arc<Operation>,
    finished: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RegisterError {
    Duplicate,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CancelError {
    NotFound,
    AlreadyCompleted,
    TimedOut,
}

pub(crate) fn owner_fingerprint(token: Option<&str>) -> String {
    token.map_or_else(
        || "anonymous".to_string(),
        |token| encode_hex(&Sha256::digest(token.as_bytes())),
    )
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(output, "{byte:02x}").expect("writing to a string cannot fail");
    }
    output
}

pub(crate) fn register(
    id: Uuid,
    owner: String,
    cancellation: QueryCancellationHandle,
) -> Result<Registration, RegisterError> {
    let mut registry = REGISTRY.lock().expect("query operation registry");
    if registry.active.contains_key(&id)
        || registry
            .completed
            .iter()
            .any(|(completed_id, _)| *completed_id == id)
    {
        return Err(RegisterError::Duplicate);
    }
    let operation = Arc::new(Operation {
        owner,
        cancellation,
        completed: Arc::new(Notify::new()),
    });
    registry.active.insert(id, Arc::clone(&operation));
    Ok(Registration {
        id,
        operation,
        finished: false,
    })
}

#[doc(hidden)]
pub fn is_active_for_test(id: Uuid) -> bool {
    REGISTRY
        .lock()
        .expect("query operation registry")
        .active
        .contains_key(&id)
}

#[doc(hidden)]
pub fn cancellation_requested_for_test(id: Uuid) -> bool {
    REGISTRY
        .lock()
        .expect("query operation registry")
        .active
        .get(&id)
        .is_some_and(|operation| operation.cancellation.is_canceled())
}

pub(crate) async fn cancel(id: Uuid, owner: &str, timeout: Duration) -> Result<(), CancelError> {
    let (operation, completed) = {
        let registry = REGISTRY.lock().expect("query operation registry");
        if registry
            .completed
            .iter()
            .any(|(completed_id, completed_owner)| *completed_id == id && completed_owner == owner)
        {
            return Err(CancelError::AlreadyCompleted);
        }
        let operation = registry
            .active
            .get(&id)
            .filter(|operation| operation.owner == owner)
            .cloned()
            .ok_or(CancelError::NotFound)?;
        let completed = operation.completed.clone().notified_owned();
        (operation, completed)
    };

    #[cfg(test)]
    tests::finish_at_cancel_wait_boundary(id);

    operation.cancellation.cancel();
    tokio::time::timeout(timeout, completed)
        .await
        .map_err(|_| CancelError::TimedOut)
}

struct CancelOnDisconnect(Option<QueryCancellationHandle>);

impl Drop for CancelOnDisconnect {
    fn drop(&mut self) {
        if let Some(cancellation) = &self.0 {
            cancellation.cancel();
        }
    }
}

impl Registration {
    pub(crate) async fn finish_after_worker<T: Send + 'static>(
        self,
        worker: impl Future<Output = T> + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        let mut disconnect = CancelOnDisconnect(Some(self.operation.cancellation.clone()));
        // This task owns registration while the blocking join is outstanding,
        // even when the request stops waiting for the result.
        let result = tokio::spawn(async move {
            let result = worker.await;
            self.finish();
            result
        })
        .await;
        disconnect.0 = None;
        result
    }

    fn finish(mut self) {
        self.remove(true);
        self.finished = true;
    }

    pub(crate) fn reject_before_worker(mut self) {
        self.operation.cancellation.cancel();
        self.remove(false);
        self.finished = true;
    }

    fn remove(&self, remember_completion: bool) {
        let mut registry = REGISTRY.lock().expect("query operation registry");
        registry.active.remove(&self.id);
        if remember_completion {
            registry
                .completed
                .push_back((self.id, self.operation.owner.clone()));
            while registry.completed.len() > COMPLETED_OPERATION_LIMIT {
                registry.completed.pop_front();
            }
        }
        self.operation.completed.notify_waiters();
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if !self.finished {
            self.operation.cancellation.cancel();
            self.remove(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::Duration;

    use super::{cancel, owner_fingerprint, register, CancelError, RegisterError, Registration};
    use cassie_runtime::controls::QueryCancellationHandle;

    thread_local! {
        static FINISH_AT_CANCEL_WAIT: RefCell<Option<Registration>> = const { RefCell::new(None) };
    }

    pub(super) fn finish_at_cancel_wait_boundary(id: uuid::Uuid) {
        let registration = FINISH_AT_CANCEL_WAIT
            .with_borrow_mut(|pending| pending.take_if(|entry| entry.id == id));
        if let Some(registration) = registration {
            registration.finish();
        }
    }

    #[test]
    fn should_acknowledge_cancel_when_completion_precedes_waiting() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let id = uuid::Uuid::new_v4();
        let owner = owner_fingerprint(Some("completion-boundary-owner"));
        let registration =
            register(id, owner.clone(), QueryCancellationHandle::new()).expect("register");
        FINISH_AT_CANCEL_WAIT.set(Some(registration));

        // Act
        let result = runtime.block_on(cancel(id, &owner, Duration::ZERO));

        // Assert
        assert!(FINISH_AT_CANCEL_WAIT.take().is_none());
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn should_cancel_owned_operation_with_cleanup_acknowledgement() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let id = uuid::Uuid::new_v4();
        let owner = owner_fingerprint(Some("session-cookie"));
        let cancellation = QueryCancellationHandle::new();
        let registration = register(id, owner.clone(), cancellation.clone()).expect("register");

        // Act
        runtime.block_on(async {
            assert_eq!(
                cancel(
                    id,
                    &owner_fingerprint(Some("other-cookie")),
                    Duration::from_millis(10)
                )
                .await,
                Err(CancelError::NotFound)
            );
            let acknowledged = async {
                tokio::task::yield_now().await;
                assert!(cancellation.is_canceled());
                registration.finish();
            };
            let (result, ()) =
                tokio::join!(cancel(id, &owner, Duration::from_secs(1)), acknowledged);

            // Assert
            assert_eq!(result, Ok(()));
        });
    }

    #[test]
    fn should_reject_duplicate_operation_ids_after_completion() {
        // Arrange
        let id = uuid::Uuid::new_v4();
        let owner = owner_fingerprint(None);
        let registration =
            register(id, owner.clone(), QueryCancellationHandle::new()).expect("register");

        // Act
        assert!(matches!(
            register(id, owner.clone(), QueryCancellationHandle::new()),
            Err(RegisterError::Duplicate)
        ));
        registration.finish();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        assert_eq!(
            runtime.block_on(cancel(id, &owner, Duration::from_millis(10))),
            Err(CancelError::AlreadyCompleted)
        );

        // Assert
    }

    #[test]
    fn should_hide_completed_operation_from_other_owners() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let id = uuid::Uuid::new_v4();
        let owner = owner_fingerprint(Some("completed-operation-owner"));
        let other_owner = owner_fingerprint(Some("other-completed-operation-owner"));
        register(id, owner.clone(), QueryCancellationHandle::new())
            .expect("register")
            .finish();

        // Act
        let other_result = runtime.block_on(cancel(id, &other_owner, Duration::ZERO));
        let owner_result = runtime.block_on(cancel(id, &owner, Duration::ZERO));

        // Assert
        assert_eq!(other_result, Err(CancelError::NotFound));
        assert_eq!(owner_result, Err(CancelError::AlreadyCompleted));
    }
}
