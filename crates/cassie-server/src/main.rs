use cassie::app::ServerOpenFailure;
use cassie::config::CassieRuntimeLimits;
use cassie::shutdown::Shutdown;
use cassie::{Cassie, CassieRuntimeConfig};
use cassie_runtime::CassieError;
use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::process::{ExitCode, Termination};
use std::sync::Arc;

/// Request execution allocates and frees many small, short-lived values on
/// whichever blocking worker runs the statement; a thread-caching allocator
/// keeps that off the shared glibc arenas.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod observability;
mod projection_hash_worker;
mod server_resources;
mod server_storage;

#[derive(Debug)]
enum ServerFailure {
    Error(Box<CassieError>),
    CloudWriterLeaseLost,
}

impl From<CassieError> for ServerFailure {
    fn from(error: CassieError) -> Self {
        Self::Error(Box::new(error))
    }
}

enum OpenedServer {
    Ready(Arc<Cassie>, Arc<Shutdown>),
    CloudWriterLeaseLost,
}

fn main() -> ExitCode {
    process_status(run_process())
}

fn process_status(result: Result<(), ServerFailure>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(ServerFailure::CloudWriterLeaseLost) => ExitCode::from(75),
        Err(ServerFailure::Error(error)) => Err::<(), _>(*error).report(),
    }
}

fn run_process() -> Result<(), ServerFailure> {
    let resource_profile = server_resources::ServerResourceProfile::detect();
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let allocator_outcome = resource_profile.apply_allocator_policy();
    #[cfg(target_os = "linux")]
    let huge_page_outcome = resource_profile.apply_huge_page_policy();

    // The limits size the runtime. A bad configuration is reported below, once logging runs.
    let config = CassieRuntimeConfig::from_server_env().map_err(CassieError::from);
    let limits = config.as_ref().map(|config| config.limits.clone());
    let runtime = server_runtime(&limits.unwrap_or_default())?;
    let traces = {
        let _runtime = runtime.enter();
        observability::init()
    };
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    allocator_outcome.log();
    #[cfg(target_os = "linux")]
    huge_page_outcome.log();
    let mut metrics = None;

    let result = runtime.block_on(async {
        let mut config = config?;
        let cloud_flush_cap = server_resources::configure(&mut config, &resource_profile)?;
        let data_dir =
            std::env::var("CASSIE_STORAGE_PATH").unwrap_or_else(|_| "./.cassie".to_string());
        let storage_config = config.clone();
        let mut stop = std::pin::pin!(shutdown_signal()?);
        // The native engine captures its host meter when opening storage.
        metrics = observability::metrics::init();
        let opened = server_storage::open_with_retry(
            move || open_server_attempt(&data_dir, storage_config.clone(), cloud_flush_cap),
            stop.as_mut(),
            server_storage::WRITER_LEASE_GRACE,
        )
        .await?;
        let Some(opened) = opened else {
            return Ok(());
        };
        let OpenedServer::Ready(cassie, lease_lost) = opened else {
            return Err(ServerFailure::CloudWriterLeaseLost);
        };
        let native_memory = cassie.midge.native_memory_configuration();
        tracing::info!(
            storage_mode = native_memory.mode,
            storage_memory_budget_bytes = native_memory.total,
            storage_cloud_wal_recovery_memory_budget_bytes = ?native_memory.cloud_wal_recovery_budget_bytes,
            storage_memtable_size_bytes = native_memory.memtable_limit,
            storage_memtable_flush_threshold_bytes = native_memory.flush_threshold,
            "Opened storage with effective native memory limits"
        );
        if let Some(recovery) = cassie.midge.cloud_wal_recovery_memory() {
            tracing::info!(
                allowance_bytes = recovery.allowance_bytes,
                read_window_bytes = recovery.read_window_bytes,
                max_frame_bytes = recovery.max_frame_bytes,
                max_pending_transaction_bytes = recovery.max_pending_transaction_bytes,
                pending_transaction_buffer_bytes = recovery.pending_transaction_buffer_bytes,
                max_memtable_encoded_bytes = recovery.max_memtable_encoded_bytes,
                target_memtable_encoded_bytes = recovery.target_memtable_encoded_bytes,
                checkpoint_workspace_bytes = recovery.checkpoint_workspace_bytes,
                peak_accounted_bytes = recovery.peak_accounted_bytes,
                "Midge startup cloud WAL recovery memory"
            );
        }
        if let Some(provider) = &metrics {
            observability::metrics::register_runtime(provider, cassie.runtime());
            observability::metrics::register_storage(provider, &cassie);
        }
        run(cassie, config, stop, &lease_lost).await
    });
    if matches!(result, Err(ServerFailure::CloudWriterLeaseLost)) {
        tracing::error!("Cloud writer lease lost; exiting so the supervisor restarts Cassie");
    }
    observability::metrics::shutdown(metrics);
    observability::shutdown(traces);
    result
}

fn server_runtime(limits: &CassieRuntimeLimits) -> Result<tokio::runtime::Runtime, CassieError> {
    server_runtime_builder(limits)
        .build()
        .map_err(|error| CassieError::Execution(format!("Tokio runtime setup failed: {error}")))
}

/// A runtime with a blocking thread for all work that `limits` admits at once.
fn server_runtime_builder(limits: &CassieRuntimeLimits) -> tokio::runtime::Builder {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder
        .enable_all()
        .max_blocking_threads(server_resources::blocking_threads(limits));
    builder
}

fn open_server_attempt(
    data_dir: &str,
    config: CassieRuntimeConfig,
    cloud_flush_cap: Option<NonZeroUsize>,
) -> Result<OpenedServer, ServerOpenFailure> {
    let lease_lost = Arc::new(Shutdown::new());
    let notify = Arc::clone(&lease_lost);
    match Cassie::try_open_for_server_with_cloud_flush_cap(
        data_dir,
        config,
        cloud_flush_cap,
        move || notify.request(),
    ) {
        Ok(cassie) => Ok(OpenedServer::Ready(Arc::new(cassie), lease_lost)),
        Err(_) if lease_lost.is_requested() => Ok(OpenedServer::CloudWriterLeaseLost),
        Err(error) => Err(error),
    }
}

async fn run(
    cassie: Arc<Cassie>,
    config: CassieRuntimeConfig,
    mut stop: Pin<&mut impl Future<Output = Result<(), CassieError>>>,
    lease_lost: &Shutdown,
) -> Result<(), ServerFailure> {
    if let Some(result) = observed_startup_shutdown(stop.as_mut(), lease_lost).await {
        return finish_server(cassie, result).await;
    }
    if let Err(error) = start_with_lease_authority(&cassie, lease_lost) {
        return finish_server(cassie, Err(error)).await;
    }

    if let Some(result) = observed_startup_shutdown(stop.as_mut(), lease_lost).await {
        return finish_server(cassie, result).await;
    }

    let shutdown = Arc::new(Shutdown::new());
    let hash_repair = cassie.begin_deferred_projection_hash_repair().map(|owner| {
        tokio::spawn(projection_hash_worker::run(
            owner,
            Arc::clone(&cassie),
            Arc::clone(&shutdown),
        ))
    });
    let pgwire = tokio::spawn(cassie::pgwire::server::run_with_shutdown(
        config.pgwire_listen.clone(),
        cassie.clone(),
        config.clone(),
        shutdown.clone(),
    ));
    let rest = tokio::spawn(cassie::rest::router::run_with_shutdown_and_admin_ui_dir(
        config.rest_listen.clone(),
        cassie.as_ref().clone(),
        shutdown.clone(),
        config.admin_ui_dir.clone().into(),
    ));

    let feedback = tokio::spawn(publish_runtime_feedback(cassie.clone(), shutdown.clone()));

    let result = supervise_listeners(&shutdown, pgwire, rest, stop, Some(lease_lost)).await;
    if let Some(worker) = hash_repair {
        if let Err(error) = worker.await {
            tracing::warn!(%error, "Projection hash worker task failed");
        }
    }
    // The publisher holds a server handle; it exits once the drain is requested.
    if feedback.await.is_err() {
        tracing::warn!("Operator feedback publisher task failed");
    }
    finish_server(cassie, result).await
}

/// How often the server persists operator feedback queued by reads.
const FEEDBACK_FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// Persists queued operator feedback off the request path until shutdown is
/// requested; `Cassie::shutdown` performs the final flush.
async fn publish_runtime_feedback(cassie: Arc<Cassie>, shutdown: Arc<Shutdown>) {
    loop {
        tokio::select! {
            () = shutdown.wait() => return,
            () = tokio::time::sleep(FEEDBACK_FLUSH_INTERVAL) => {}
        }
        let flushing = Arc::clone(&cassie);
        match tokio::task::spawn_blocking(move || flushing.flush_runtime_feedback()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "Operator feedback flush failed"),
            Err(error) => tracing::warn!(%error, "Operator feedback flush task failed"),
        }
    }
}

fn start_with_lease_authority(cassie: &Cassie, lease_lost: &Shutdown) -> Result<(), ServerFailure> {
    if lease_lost.is_requested() {
        return Err(ServerFailure::CloudWriterLeaseLost);
    }
    let startup = observability::startup_recovery(|| cassie.startup());
    if lease_lost.is_requested() {
        return Err(ServerFailure::CloudWriterLeaseLost);
    }
    startup.map_err(ServerFailure::from)
}

async fn supervise_listeners(
    shutdown: &Shutdown,
    mut pgwire: tokio::task::JoinHandle<Result<(), CassieError>>,
    mut rest: tokio::task::JoinHandle<Result<(), CassieError>>,
    mut stop: Pin<&mut impl Future<Output = Result<(), CassieError>>>,
    cloud_writer_lease_lost: Option<&Shutdown>,
) -> Result<(), ServerFailure> {
    let (trigger, pgwire, rest) = tokio::select! {
        result = &mut pgwire => (listener_result(result), None, Some(rest)),
        result = &mut rest => (listener_result(result), Some(pgwire), None),
        signal = &mut stop => (signal, Some(pgwire), Some(rest)),
        () = wait_for_cloud_writer_lease_loss(cloud_writer_lease_lost) => (Ok(()), Some(pgwire), Some(rest)),
    };
    // The native latch takes precedence over a stop or listener exit already
    // selected when this supervisor takes ownership of the drain.
    let lease_lost = cloud_writer_lease_lost.is_some_and(Shutdown::is_requested);
    shutdown.request();
    let outcome = trigger.and(drain_listeners(pgwire, rest).await);
    if !lease_lost {
        return outcome.map_err(ServerFailure::from);
    }
    if let Err(error) = outcome {
        tracing::warn!(%error, "Another server error coincided with cloud writer lease loss");
    }
    Err(ServerFailure::CloudWriterLeaseLost)
}

async fn wait_for_cloud_writer_lease_loss(lease_lost: Option<&Shutdown>) {
    if let Some(lease_lost) = lease_lost {
        lease_lost.wait().await;
    } else {
        std::future::pending::<()>().await;
    }
}

async fn drain_listeners(
    pgwire: Option<tokio::task::JoinHandle<Result<(), CassieError>>>,
    rest: Option<tokio::task::JoinHandle<Result<(), CassieError>>>,
) -> Result<(), CassieError> {
    let (pgwire_result, rest_result) = tokio::join!(join_server(pgwire), join_server(rest));
    pgwire_result.and(rest_result)
}

async fn observed_startup_shutdown(
    stop: Pin<&mut impl Future<Output = Result<(), CassieError>>>,
    lease_lost: &Shutdown,
) -> Option<Result<(), ServerFailure>> {
    let signal = tokio::select! {
        biased;
        () = lease_lost.wait() => return Some(Err(ServerFailure::CloudWriterLeaseLost)),
        signal = stop => Some(signal),
        () = std::future::ready(()) => None,
    };
    if lease_lost.is_requested() {
        Some(Err(ServerFailure::CloudWriterLeaseLost))
    } else {
        signal.map(|signal| signal.map_err(ServerFailure::from))
    }
}

async fn drop_cassie(cassie: Arc<Cassie>) -> Result<(), CassieError> {
    cassie.shutdown();
    tokio::task::spawn_blocking(move || drop(cassie))
        .await
        .map_err(|error| CassieError::Execution(format!("Cassie shutdown task failed: {error}")))
}

async fn finish_server(
    cassie: Arc<Cassie>,
    result: Result<(), ServerFailure>,
) -> Result<(), ServerFailure> {
    let dropped = drop_cassie(cassie).await;
    if matches!(result, Err(ServerFailure::CloudWriterLeaseLost)) {
        if let Err(error) = dropped {
            tracing::warn!(%error, "Storage cleanup failed after cloud writer lease loss");
        }
    } else {
        dropped?;
    }
    result
}

async fn join_server(
    handle: Option<tokio::task::JoinHandle<Result<(), CassieError>>>,
) -> Result<(), CassieError> {
    match handle {
        Some(handle) => listener_result(handle.await),
        None => Ok(()),
    }
}

fn listener_result(
    result: Result<Result<(), CassieError>, tokio::task::JoinError>,
) -> Result<(), CassieError> {
    result.map_err(|error| CassieError::Execution(error.to_string()))?
}

fn shutdown_signal() -> Result<impl Future<Output = Result<(), CassieError>>, CassieError> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut terminate = signal(SignalKind::terminate())
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        let mut interrupt = signal(SignalKind::interrupt())
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        Ok(async move {
            tokio::select! {
                _ = interrupt.recv() => Ok(()),
                _ = terminate.recv() => Ok(()),
            }
        })
    }

    #[cfg(not(unix))]
    {
        Ok(async {
            tokio::signal::ctrl_c()
                .await
                .map_err(|error| CassieError::Execution(error.to_string()))
        })
    }
}

#[cfg(test)]
mod server_shutdown_tests {
    use super::{
        process_status, run, server_runtime_builder, supervise_listeners, Arc, Cassie,
        CassieRuntimeConfig, CassieRuntimeLimits, ExitCode, Future, Pin, ServerFailure, Shutdown,
    };
    use cassie_runtime::CassieError;
    use std::future::{pending, poll_fn, ready};
    use std::task::Poll;
    use std::time::Duration;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;

    const HANG_GUARD: Duration = Duration::from_secs(10);

    type Outcome = Result<(), CassieError>;
    type Supervision = Result<(), ServerFailure>;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("server test runtime")
    }

    fn held_listener(outcome: Outcome) -> (JoinHandle<Outcome>, oneshot::Sender<()>) {
        let (release, held) = oneshot::channel();
        let task = tokio::spawn(async move {
            held.await.expect("release admitted listener cleanup");
            outcome
        });
        (task, release)
    }

    async fn poll_once<F: Future>(mut task: Pin<&mut F>) -> Poll<F::Output> {
        poll_fn(|cx| Poll::Ready(task.as_mut().poll(cx))).await
    }

    async fn finish_supervision(
        before_release: Poll<Supervision>,
        supervision: Pin<&mut impl Future<Output = Supervision>>,
    ) -> Supervision {
        match before_release {
            Poll::Pending => tokio::time::timeout(HANG_GUARD, supervision)
                .await
                .expect("supervisor finishes released cleanup"),
            Poll::Ready(outcome) => outcome,
        }
    }

    async fn supervise_stop_with_held_listeners(
        stop: impl Future<Output = Outcome>,
        lease_lost: &Shutdown,
    ) -> Supervision {
        let shutdown = Shutdown::new();
        let (pgwire_released, pgwire_held) = oneshot::channel();
        let (pgwire_finished, pgwire_done) = oneshot::channel();
        let pgwire = tokio::spawn(async move {
            pgwire_held.await.expect("release pgwire cleanup");
            pgwire_finished.send(()).expect("pgwire cleanup observed");
            Ok(())
        });
        let (rest, release_rest) = held_listener(Ok(()));
        let mut stop = std::pin::pin!(stop);
        let mut supervision = std::pin::pin!(supervise_listeners(
            &shutdown,
            pgwire,
            rest,
            stop.as_mut(),
            Some(lease_lost),
        ));
        assert!(poll_once(supervision.as_mut()).await.is_pending());
        assert!(shutdown.is_requested());
        pgwire_released.send(()).expect("release pgwire");
        tokio::time::timeout(HANG_GUARD, pgwire_done)
            .await
            .expect("pgwire cleanup hang guard")
            .expect("pgwire finishes cleanup");
        let rest_held = poll_once(supervision.as_mut()).await;
        assert!(rest_held.is_pending(), "REST cleanup is still held");
        release_rest.send(()).expect("release REST");
        finish_supervision(rest_held, supervision).await
    }

    #[test]
    fn should_size_the_blocking_pool_from_the_limits_of_the_server() {
        // Arrange
        let limits = CassieRuntimeLimits {
            pgwire_max_connections: 3,
            rest_max_blocking_workers: 2,
            max_password_auth_workers: 1,
            ..CassieRuntimeLimits::default()
        };

        // Act
        let builder = format!("{:?}", server_runtime_builder(&limits));

        // Assert
        assert!(builder.contains("max_blocking_threads: 38,"), "{builder}");
    }

    #[test]
    fn should_prefer_latched_writer_lease_loss_when_stop_becomes_ready() {
        // Arrange
        let lease_lost = Shutdown::new();
        let stop = poll_fn(|_| {
            lease_lost.request();
            Poll::Ready(Ok(()))
        });

        // Act
        let outcome = runtime().block_on(supervise_stop_with_held_listeners(stop, &lease_lost));

        // Assert
        assert!(matches!(&outcome, Err(ServerFailure::CloudWriterLeaseLost)));
        assert_eq!(process_status(outcome), ExitCode::from(75));
    }

    #[test]
    fn should_exit_successfully_after_draining_listeners_on_a_healthy_stop() {
        // Arrange
        let lease_lost = Shutdown::new();
        let stop = ready(Ok(()));

        // Act
        let outcome = runtime().block_on(supervise_stop_with_held_listeners(stop, &lease_lost));

        // Assert
        assert!(outcome.is_ok());
        assert_eq!(process_status(outcome), ExitCode::SUCCESS);
    }

    #[test]
    fn should_prefer_latched_writer_lease_loss_to_ready_stop_before_startup() {
        // Arrange
        let config = CassieRuntimeConfig::default();
        let cassie =
            Arc::new(Cassie::new_in_memory_with_config(config.clone()).expect("memory Cassie"));
        let lease_lost = Shutdown::new();
        lease_lost.request();
        let mut stop = std::pin::pin!(ready(Ok(())));

        // Act
        let outcome = runtime().block_on(run(cassie, config, stop.as_mut(), &lease_lost));

        // Assert
        assert!(matches!(&outcome, Err(ServerFailure::CloudWriterLeaseLost)));
        assert_eq!(process_status(outcome), ExitCode::from(75));
    }

    #[test]
    fn should_prefer_writer_lease_loss_at_the_post_startup_stop_boundary() {
        // Arrange
        let config = CassieRuntimeConfig::default();
        let cassie =
            Arc::new(Cassie::new_in_memory_with_config(config.clone()).expect("memory Cassie"));
        let lease_lost = Shutdown::new();
        let mut before_startup = true;
        let mut stop = std::pin::pin!(poll_fn(|_| {
            if std::mem::take(&mut before_startup) {
                return Poll::Pending;
            }
            lease_lost.request();
            Poll::Ready(Ok(()))
        }));

        // Act
        let outcome = runtime().block_on(run(cassie, config, stop.as_mut(), &lease_lost));

        // Assert
        assert!(matches!(&outcome, Err(ServerFailure::CloudWriterLeaseLost)));
        assert_eq!(process_status(outcome), ExitCode::from(75));
    }

    #[test]
    fn should_drain_rest_when_pgwire_fails_during_shutdown() {
        // Arrange
        runtime().block_on(async {
            let shutdown = Arc::new(Shutdown::new());
            let pgwire_shutdown = Arc::clone(&shutdown);
            let (failed, pgwire_failed) = oneshot::channel();
            let pgwire = tokio::spawn(async move {
                pgwire_shutdown.wait().await;
                failed.send(()).expect("observe pgwire failure");
                Err(CassieError::Execution("pgwire failed".into()))
            });
            let (rest, release_rest) =
                held_listener(Err(CassieError::Execution("rest failed".into())));
            let mut stop = std::pin::pin!(ready(Ok(())));
            let mut supervision = std::pin::pin!(supervise_listeners(
                &shutdown,
                pgwire,
                rest,
                stop.as_mut(),
                None
            ));

            // Act
            assert!(poll_once(supervision.as_mut()).await.is_pending());
            tokio::time::timeout(HANG_GUARD, pgwire_failed)
                .await
                .expect("pgwire failed after observing shutdown")
                .unwrap();
            let before_release = poll_once(supervision.as_mut()).await;
            let draining = before_release.is_pending();
            release_rest.send(()).unwrap();
            let outcome = finish_supervision(before_release, supervision).await;

            // Assert
            assert!(draining, "REST cleanup was still held");
            assert!(
                matches!(outcome, Err(ServerFailure::Error(error)) if matches!(error.as_ref(),
                CassieError::Execution(message) if message == "pgwire failed"))
            );
        });
    }

    #[test]
    fn should_drain_pgwire_after_a_rest_listener_join_error() {
        // Arrange
        runtime().block_on(async {
            let shutdown = Shutdown::new();
            let (pgwire, release_pgwire) = held_listener(Ok(()));
            let rest = tokio::spawn(pending());
            rest.abort();
            let mut stop = std::pin::pin!(pending());
            let mut supervision = std::pin::pin!(supervise_listeners(
                &shutdown,
                pgwire,
                rest,
                stop.as_mut(),
                None
            ));

            // Act
            let before_release = tokio::time::timeout(HANG_GUARD, async {
                tokio::select! {
                    biased;
                    result = &mut supervision => Poll::Ready(result),
                    () = shutdown.wait() => Poll::Pending,
                }
            })
            .await
            .expect("the join error initiates shutdown");
            let draining = before_release.is_pending();
            release_pgwire.send(()).unwrap();
            let outcome = finish_supervision(before_release, supervision).await;

            // Assert
            assert!(draining, "pgwire cleanup was still held");
            assert!(
                matches!(outcome, Err(ServerFailure::Error(error)) if matches!(error.as_ref(),
                CassieError::Execution(message) if message.contains("cancelled")))
            );
        });
    }

    #[test]
    fn should_drain_listeners_when_reading_the_shutdown_signal_fails() {
        // Arrange
        runtime().block_on(async {
            let shutdown = Shutdown::new();
            let (release_pgwire, pgwire_held) = oneshot::channel();
            let (finished, pgwire_finished) = oneshot::channel();
            let pgwire = tokio::spawn(async move {
                pgwire_held.await.expect("release pgwire cleanup");
                finished.send(()).expect("observe pgwire completion");
                Err(CassieError::Execution("pgwire failed".into()))
            });
            let (rest, release_rest) = held_listener(Ok(()));
            let mut stop =
                std::pin::pin!(ready(Err(CassieError::Execution("signal failed".into()))));
            let mut supervision = std::pin::pin!(supervise_listeners(
                &shutdown,
                pgwire,
                rest,
                stop.as_mut(),
                None
            ));

            // Act
            let both_held = poll_once(supervision.as_mut()).await;
            let latched = shutdown.is_requested();
            release_pgwire.send(()).unwrap();
            tokio::time::timeout(HANG_GUARD, pgwire_finished)
                .await
                .expect("pgwire cleanup released")
                .unwrap();
            let rest_held = if both_held.is_pending() {
                poll_once(supervision.as_mut()).await
            } else {
                both_held
            };
            let draining = rest_held.is_pending();
            release_rest.send(()).unwrap();
            let outcome = finish_supervision(rest_held, supervision).await;

            // Assert
            assert!(
                latched && draining,
                "shutdown must latch while cleanup is held"
            );
            assert!(
                matches!(outcome, Err(ServerFailure::Error(error)) if matches!(error.as_ref(),
                CassieError::Execution(message) if message == "signal failed"))
            );
        });
    }

    #[test]
    fn should_drain_listeners_after_cloud_writer_lease_loss() {
        // Arrange
        runtime().block_on(async {
            let shutdown = Shutdown::new();
            let cloud_writer_lease_lost = Shutdown::new();
            let (pgwire, release_pgwire) = held_listener(Ok(()));
            let (rest, release_rest) = held_listener(Ok(()));
            let mut stop = std::pin::pin!(pending());
            let mut supervision = std::pin::pin!(supervise_listeners(
                &shutdown,
                pgwire,
                rest,
                stop.as_mut(),
                Some(&cloud_writer_lease_lost),
            ));

            // Act
            cloud_writer_lease_lost.request();
            let before_release = poll_once(supervision.as_mut()).await;
            let shutdown_started = shutdown.is_requested();
            let draining = before_release.is_pending();
            release_pgwire.send(()).unwrap();
            release_rest.send(()).unwrap();
            let outcome = finish_supervision(before_release, supervision).await;

            // Assert
            assert!(shutdown_started, "native lease loss must initiate shutdown");
            assert!(
                draining,
                "supervisor must retain admitted cleanup ownership"
            );
            assert!(matches!(&outcome, Err(ServerFailure::CloudWriterLeaseLost)));
            assert_eq!(process_status(outcome), ExitCode::from(75));
        });
    }
}
