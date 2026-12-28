use super::{str, Arc, Cassie};
use cassie_runtime::CassieError;
#[cfg(debug_assertions)]
use std::collections::HashMap;
#[cfg(debug_assertions)]
use std::sync::{Mutex, OnceLock};

#[cfg(all(test, feature = "replay-benchmark-observation"))]
#[path = "blocking/native_data_policy_observer.rs"]
mod native_data_policy_observer;
#[cfg(all(test, feature = "replay-benchmark-observation"))]
pub(in crate::pgwire::connection) use native_data_policy_observer::arm;

#[cfg(test)]
#[path = "blocking/cleanup_test_hooks.rs"]
pub(in crate::pgwire::connection) mod cleanup_test_hooks;

#[cfg(debug_assertions)]
static NEXT_RETRYABLE_FAILURES_FOR_TEST: OnceLock<Mutex<HashMap<usize, String>>> = OnceLock::new();

pub(super) async fn prepare_pgwire_worker(
    cassie: &Cassie,
    session: &crate::app::CassieSession,
    statement: &crate::sql::ast::QueryStatement,
    cancellation: &cassie_runtime::controls::QueryCancellationHandle,
) -> Result<Option<crate::runtime::PgwireQueryAdmission>, CassieError> {
    let admission = cassie.prepare_pgwire_query_admission(session, statement, cancellation);
    tokio::select! {
        biased;
        () = crate::pgwire::server::wait_for_query_admission_shutdown() => {
            // No worker will capture this operation. A previous statement can
            // still own an implicit transaction in this same Simple Query.
            session.reject_operation_admission();
            Err(CassieError::QueryCanceled)
        }
        result = admission => Ok(result),
    }
}

/// Waits for the query worker of work that is not a statement execution, such
/// as the filter of a `COPY`. Server shutdown ends the wait.
pub(super) async fn wait_for_worker_until_shutdown<T>(
    wait: Option<impl std::future::Future<Output = Result<T, CassieError>>>,
) -> Result<Option<T>, CassieError> {
    let Some(wait) = wait else {
        return Ok(None);
    };
    tokio::select! {
        biased;
        () = crate::pgwire::server::wait_for_query_admission_shutdown() => Err(CassieError::QueryCanceled),
        worker = wait => worker.map(Some),
    }
}

pub(super) async fn run_pgwire_blocking<T>(
    cassie: Arc<Cassie>,
    operation_name: &'static str,
    operation: impl FnOnce(Arc<Cassie>) -> Result<T, CassieError> + Send + 'static,
) -> Result<T, CassieError>
where
    T: Send + 'static,
{
    run_pgwire_blocking_with_error(cassie, operation_name, operation).await
}

pub(super) async fn run_pgwire_blocking_with_error<T, E>(
    cassie: Arc<Cassie>,
    operation_name: &'static str,
    operation: impl FnOnce(Arc<Cassie>) -> Result<T, E> + Send + 'static,
) -> Result<T, E>
where
    T: Send + 'static,
    E: From<CassieError> + Send + 'static,
{
    let runtime = cassie.runtime().clone();
    let started_at = std::time::Instant::now();
    runtime.record_pgwire_boundary_started(operation_name);

    #[cfg(debug_assertions)]
    if let Some(message) = take_retryable_failure_for_test(&cassie) {
        runtime.record_pgwire_boundary_error(operation_name, started_at.elapsed());
        return Err(CassieError::StorageRetryable(message.into()).into());
    }

    let cleanup_cassie = Arc::clone(&cassie);
    #[cfg(test)]
    let probe_key = cleanup_test_hooks::key(&cassie);
    #[cfg(test)]
    let connection_admission = super::worker_lease::current_admission_for_test();
    #[cfg(feature = "replay-benchmark-observation")]
    let worker_runtime = Arc::clone(&runtime);
    let worker = super::worker_lease::spawn_owned_blocking(move || {
        #[cfg(feature = "replay-benchmark-observation")]
        let worker_started = std::time::Instant::now();
        let operation_call = || {
            #[cfg(test)]
            super::wire_lifecycle_tests::pause_worker(
                probe_key,
                operation_name,
                super::wire_lifecycle_tests::WorkerBoundary::Before,
                connection_admission.clone(),
            );
            #[cfg(all(test, feature = "replay-benchmark-observation"))]
            {
                native_data_policy_observer::observe_worker(&cleanup_cassie, operation_name, || {
                    operation(cassie)
                })
            }
            #[cfg(not(all(test, feature = "replay-benchmark-observation")))]
            {
                operation(cassie)
            }
        };
        #[cfg(feature = "replay-benchmark-observation")]
        let (result, observation) =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cassie_storage::adapter::observe_pgwire_worker(operation_call)
            })) {
                Ok((result, observation)) => (Ok(result), Some(observation)),
                Err(payload) => (Err(payload), None),
            };
        #[cfg(not(feature = "replay-benchmark-observation"))]
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation_call));
        #[cfg(test)]
        super::wire_lifecycle_tests::pause_worker(
            probe_key,
            operation_name,
            super::wire_lifecycle_tests::WorkerBoundary::After,
            connection_admission.clone(),
        );
        #[cfg(feature = "replay-benchmark-observation")]
        let operation_elapsed = worker_started.elapsed();
        #[cfg(feature = "replay-benchmark-observation")]
        let cleanup_started = std::time::Instant::now();
        let recovery_allowed = cleanup_cassie.check_storage_recovery_required().is_ok();
        #[cfg(test)]
        let mut probe = cleanup_test_hooks::take(probe_key);
        #[cfg(test)]
        if let Some(probe) = probe.as_mut() {
            probe.before_cleanup(recovery_allowed, connection_admission);
        }
        if recovery_allowed {
            #[cfg(test)]
            if let Some(probe) = probe.as_ref() {
                probe.record_call();
            }
            let _ = cleanup_cassie.run_deferred_schema_cleanup();
        }
        #[cfg(test)]
        if let Some(probe) = probe {
            probe.finish();
        }
        #[cfg(feature = "replay-benchmark-observation")]
        worker_runtime.record_pgwire_worker_observation(
            operation_name,
            worker_started.duration_since(started_at),
            operation_elapsed,
            cleanup_started.elapsed(),
            observation,
        );
        match result {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    });
    #[cfg(test)]
    if cleanup_test_hooks::abort_before_start(probe_key) {
        worker.abort();
        cleanup_test_hooks::queued_abort_requested(probe_key);
    }
    record_pgwire_result(&runtime, operation_name, started_at, worker.await)
}

fn record_pgwire_result<T, E>(
    runtime: &crate::runtime::RuntimeState,
    operation_name: &'static str,
    started_at: std::time::Instant,
    result: Result<Result<T, E>, tokio::task::JoinError>,
) -> Result<T, E>
where
    E: From<CassieError>,
{
    match result {
        Ok(result) => match result {
            Ok(value) => {
                runtime.record_pgwire_boundary_completed(operation_name, started_at.elapsed());
                Ok(value)
            }
            Err(error) => {
                runtime.record_pgwire_boundary_error(operation_name, started_at.elapsed());
                Err(error)
            }
        },
        Err(error) => {
            runtime.record_pgwire_boundary_join_failed(operation_name, started_at.elapsed());
            Err(CassieError::StorageRetryable(
                format!("pgwire blocking boundary '{operation_name}' failed: {error}").into(),
            )
            .into())
        }
    }
}

#[cfg(debug_assertions)]
pub(super) fn arm_next_retryable_failure_for_test(cassie: &Cassie, message: impl Into<String>) {
    retryable_failures_for_test()
        .lock()
        .expect("pgwire retryable failure test registry")
        .insert(runtime_key_for_test(cassie), message.into());
}

#[cfg(debug_assertions)]
pub(super) fn retryable_failure_armed(cassie: &Cassie) -> bool {
    NEXT_RETRYABLE_FAILURES_FOR_TEST
        .get()
        .is_some_and(|failures| {
            failures
                .lock()
                .expect("pgwire retryable failure test registry")
                .contains_key(&runtime_key_for_test(cassie))
        })
}

#[cfg(debug_assertions)]
fn take_retryable_failure_for_test(cassie: &Cassie) -> Option<String> {
    retryable_failures_for_test()
        .lock()
        .expect("pgwire retryable failure test registry")
        .remove(&runtime_key_for_test(cassie))
}

#[cfg(debug_assertions)]
fn retryable_failures_for_test() -> &'static Mutex<HashMap<usize, String>> {
    NEXT_RETRYABLE_FAILURES_FOR_TEST.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(debug_assertions)]
fn runtime_key_for_test(cassie: &Cassie) -> usize {
    Arc::as_ptr(cassie.runtime()).cast::<()>() as usize
}

#[cfg(test)]
#[path = "blocking/tests.rs"]
mod tests;
