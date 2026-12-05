use cassie::shutdown::Shutdown;
use cassie::{Cassie, CassieError, CassieRuntimeConfig};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

mod observability;
mod server_resources;
mod server_storage;

fn main() -> Result<(), CassieError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| CassieError::Execution(format!("Tokio runtime setup failed: {error}")))?;
    let traces = {
        let _runtime = runtime.enter();
        observability::init()
    };
    let mut metrics = None;

    let result = runtime.block_on(async {
        let mut config = CassieRuntimeConfig::from_server_env()?;
        server_resources::configure(&mut config)?;
        let data_dir =
            std::env::var("CASSIE_STORAGE_PATH").unwrap_or_else(|_| "./.cassie".to_string());
        let storage_config = config.clone();
        let mut stop = std::pin::pin!(shutdown_signal()?);
        let opened = server_storage::open_with_retry(
            move || Cassie::try_open_for_server(&data_dir, storage_config.clone()),
            stop.as_mut(),
            server_storage::CLOUD_WRITER_LEASE_GRACE,
        )
        .await?;
        let Some(cassie) = opened.map(Arc::new) else {
            return Ok(());
        };
        let native_memory = cassie.midge.native_memory_configuration();
        tracing::info!(
            storage_mode = native_memory.mode,
            storage_memory_budget_bytes = native_memory.total,
            storage_memtable_size_bytes = native_memory.memtable_limit,
            "Opened storage with effective native memory limits"
        );
        metrics = observability::metrics::init(cassie.runtime());
        run(cassie, config, stop).await
    });
    observability::metrics::shutdown(metrics);
    observability::shutdown(traces);
    result
}

async fn run(
    cassie: Arc<Cassie>,
    config: CassieRuntimeConfig,
    mut stop: Pin<&mut impl Future<Output = Result<(), CassieError>>>,
) -> Result<(), CassieError> {
    if let Some(signal) = observed_shutdown(stop.as_mut()).await {
        drop_cassie(cassie).await?;
        return signal;
    }
    if let Err(error) = cassie.startup() {
        drop_cassie(cassie).await?;
        return Err(error);
    }

    if let Some(signal) = observed_shutdown(stop.as_mut()).await {
        drop_cassie(cassie).await?;
        return signal;
    }

    let shutdown = Arc::new(Shutdown::new());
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

    let result = supervise_listeners(&shutdown, pgwire, rest, stop, None).await;
    drop_cassie(cassie).await?;
    result
}

async fn supervise_listeners(
    shutdown: &Shutdown,
    mut pgwire: tokio::task::JoinHandle<Result<(), CassieError>>,
    mut rest: tokio::task::JoinHandle<Result<(), CassieError>>,
    mut stop: Pin<&mut impl Future<Output = Result<(), CassieError>>>,
    _cloud_writer_lease_lost: Option<&Shutdown>,
) -> Result<(), CassieError> {
    tokio::select! {
        pgwire_result = &mut pgwire => {
            shutdown.request();
            let rest_result = join_server(rest).await;
            listener_result(pgwire_result).and(rest_result)
        }
        rest_result = &mut rest => {
            shutdown.request();
            let pgwire_result = join_server(pgwire).await;
            listener_result(rest_result).and(pgwire_result)
        }
        signal = &mut stop => {
            shutdown.request();
            let (pgwire_result, rest_result) = tokio::join!(join_server(pgwire), join_server(rest));
            signal.and(pgwire_result).and(rest_result)
        }
    }
}

async fn observed_shutdown(
    stop: Pin<&mut impl Future<Output = Result<(), CassieError>>>,
) -> Option<Result<(), CassieError>> {
    tokio::select! {
        biased;
        signal = stop => Some(signal),
        () = std::future::ready(()) => None,
    }
}

async fn drop_cassie(cassie: Arc<Cassie>) -> Result<(), CassieError> {
    cassie.shutdown();
    tokio::task::spawn_blocking(move || drop(cassie))
        .await
        .map_err(|error| CassieError::Execution(format!("Cassie shutdown task failed: {error}")))
}

async fn join_server(
    handle: tokio::task::JoinHandle<Result<(), CassieError>>,
) -> Result<(), CassieError> {
    listener_result(handle.await)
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
    use super::{supervise_listeners, Arc, CassieError, Future, Pin, Shutdown};
    use std::future::{pending, poll_fn, ready};
    use std::task::Poll;
    use std::time::Duration;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;

    const HANG_GUARD: Duration = Duration::from_secs(10);

    type Outcome = Result<(), CassieError>;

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
        before_release: Poll<Outcome>,
        supervision: Pin<&mut impl Future<Output = Outcome>>,
    ) -> Outcome {
        match before_release {
            Poll::Pending => tokio::time::timeout(HANG_GUARD, supervision)
                .await
                .expect("supervisor finishes released cleanup"),
            Poll::Ready(outcome) => outcome,
        }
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
            let mut supervision =
                std::pin::pin!(supervise_listeners(&shutdown, pgwire, rest, stop.as_mut(), None));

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
            assert!(matches!(outcome, Err(CassieError::Execution(message)) if message == "pgwire failed"));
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
            let mut supervision =
                std::pin::pin!(supervise_listeners(&shutdown, pgwire, rest, stop.as_mut(), None));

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
            assert!(matches!(outcome, Err(CassieError::Execution(message)) if message.contains("cancelled")));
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
            let mut stop = std::pin::pin!(ready(Err(CassieError::Execution("signal failed".into()))));
            let mut supervision =
                std::pin::pin!(supervise_listeners(&shutdown, pgwire, rest, stop.as_mut(), None));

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
            assert!(latched && draining, "shutdown must latch while cleanup is held");
            assert!(matches!(outcome, Err(CassieError::Execution(message)) if message == "signal failed"));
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
            assert!(outcome.is_err(), "a fenced writer must fail after draining");
        });
    }
}
