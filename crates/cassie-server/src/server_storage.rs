use cassie::app::ServerOpenFailure as OpenFailure;
use cassie_runtime::CassieError;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

pub(super) const CLOUD_WRITER_LEASE_GRACE: Duration = Duration::from_secs(60);
const LEASE_RETRY_INTERVAL: Duration = Duration::from_secs(1);

pub(super) async fn open_with_retry<T: Send + 'static>(
    open: impl Fn() -> Result<T, OpenFailure> + Send + Sync + 'static,
    mut stop: Pin<&mut impl Future<Output = Result<(), CassieError>>>,
    retry_window: Duration,
) -> Result<Option<T>, CassieError> {
    let deadline = Instant::now() + retry_window;
    let open = Arc::new(open);
    loop {
        let attempt = Arc::clone(&open);
        let mut worker = tokio::select! {
            biased;
            signal = &mut stop => return signal.map(|()| None),
            attempt = std::future::ready(attempt) => tokio::task::spawn_blocking(move || attempt()),
        };
        let result = tokio::select! {
            biased;
            signal = &mut stop => {
                retire_storage_open(worker).await?;
                return signal.map(|()| None);
            }
            result = &mut worker => result.map_err(|error| storage_task_error(&error))?,
        };
        let last_error = match result {
            Ok(opened) => return Ok(Some(opened)),
            Err(OpenFailure::Terminal(error)) => return Err(*error),
            Err(OpenFailure::LeaseHeld(error)) => error,
        };
        let now = Instant::now();
        if now >= deadline {
            return Err(*last_error);
        }
        tracing::info!(
            remaining_ms = deadline.duration_since(now).as_millis(),
            error = %last_error,
            "Waiting for the cloud writer lease"
        );
        tokio::select! {
            biased;
            signal = &mut stop => return signal.map(|()| None),
            () = tokio::time::sleep_until((now + LEASE_RETRY_INTERVAL).min(deadline)) => {}
        }
        if Instant::now() >= deadline {
            return Err(*last_error);
        }
    }
}

async fn retire_storage_open<T: Send + 'static>(
    worker: tokio::task::JoinHandle<Result<T, OpenFailure>>,
) -> Result<(), CassieError> {
    // Tokio cancels a queued blocking task, but an already-running open must finish.
    worker.abort();
    let result = match worker.await {
        Ok(result) => result,
        Err(error) if error.is_cancelled() => return Ok(()),
        Err(error) => return Err(storage_task_error(&error)),
    };
    match result {
        Ok(opened) => {
            tokio::task::spawn_blocking(move || drop(opened))
                .await
                .map_err(|error| storage_task_error(&error))?;
        }
        Err(OpenFailure::LeaseHeld(error) | OpenFailure::Terminal(error)) => {
            tracing::debug!(%error, "Storage open ended after server shutdown");
        }
    }
    Ok(())
}

fn storage_task_error(error: &tokio::task::JoinError) -> CassieError {
    CassieError::Execution(format!("storage startup task failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{open_with_retry, Duration, OpenFailure};
    use cassie_runtime::CassieError;
    use std::future::pending;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use tokio::sync::Notify;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("test runtime")
    }

    fn lease_error() -> CassieError {
        CassieError::Storage("Writer lease held: prior instance is still fenced".into())
    }

    #[test]
    fn should_retry_a_writer_lease_until_native_open_succeeds() {
        // Arrange
        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&attempts);

        // Act
        let opened = runtime().block_on(async {
            open_with_retry(
                move || {
                    if observed.fetch_add(1, Ordering::SeqCst) < 2 {
                        Err(OpenFailure::LeaseHeld(Box::new(lease_error())))
                    } else {
                        Ok(10)
                    }
                },
                std::pin::pin!(pending()),
                Duration::from_secs(5),
            )
            .await
        });

        // Assert
        assert_eq!(opened.expect("native lease became available"), Some(10));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn should_return_the_last_lease_error_when_the_retry_window_expires() {
        // Arrange
        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&attempts);

        // Act
        let opened = runtime().block_on(async {
            open_with_retry(
                move || {
                    let number = observed.fetch_add(1, Ordering::SeqCst) + 1;
                    Err::<(), _>(OpenFailure::LeaseHeld(Box::new(CassieError::Storage(
                        format!("writer lease still held after attempt {number}"),
                    ))))
                },
                std::pin::pin!(pending()),
                Duration::from_secs(2),
            )
            .await
        });

        // Assert
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(opened
            .expect_err("native owner stays active")
            .to_string()
            .contains("attempt 2"));
    }

    #[test]
    fn should_return_a_terminal_open_error_without_retry() {
        // Arrange
        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&attempts);

        // Act
        let opened = runtime().block_on(async {
            open_with_retry(
                move || {
                    observed.fetch_add(1, Ordering::SeqCst);
                    Err::<(), _>(OpenFailure::Terminal(Box::new(lease_error())))
                },
                std::pin::pin!(pending()),
                Duration::from_secs(5),
            )
            .await
        });

        // Assert
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(
            opened.expect_err("terminal failure").to_string(),
            lease_error().to_string()
        );
    }

    struct OpenedEngine(Arc<AtomicBool>);

    impl Drop for OpenedEngine {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn should_finish_owned_storage_open_before_stopping() {
        // Arrange
        let opened = Arc::new(Notify::new());
        let stop = Arc::new(Notify::new());
        let stop_observed = Arc::new(Notify::new());
        let closed = Arc::new(AtomicBool::new(false));
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let worker_entered = Arc::clone(&opened);
        let observed_stop = Arc::clone(&stop_observed);
        let shutdown = Arc::clone(&stop);
        let engine_closed = Arc::clone(&closed);

        // Act
        let (finished_early, result) = runtime().block_on(async {
            let worker = tokio::spawn(async move {
                open_with_retry(
                    move || {
                        worker_entered.notify_one();
                        release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(5))
                            .expect("release native open");
                        Ok(OpenedEngine(Arc::clone(&engine_closed)))
                    },
                    std::pin::pin!(async move {
                        shutdown.notified().await;
                        observed_stop.notify_one();
                        Ok(())
                    }),
                    Duration::from_secs(5),
                )
                .await
            });
            opened.notified().await;
            stop.notify_one();
            stop_observed.notified().await;
            let finished_early = worker.is_finished();
            release_tx.send(()).expect("allow native open to finish");
            let result = worker.await.expect("startup worker").expect("server stops");
            (finished_early, result)
        });

        // Assert
        assert!(!finished_early, "startup must retain its native open");
        assert!(result.is_none());
        assert!(closed.load(Ordering::SeqCst));
    }

    #[test]
    fn should_cancel_a_queued_native_open_on_shutdown() {
        // Arrange
        use std::future::{poll_fn, Future};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .max_blocking_threads(1)
            .build()
            .expect("runtime with one blocking slot");
        let entered_blocker = Arc::new(Notify::new());
        let retry_queued = Arc::new(Notify::new());
        let stop = Arc::new(Notify::new());
        let stop_observed = Arc::new(Notify::new());
        let attempts = Arc::new(AtomicUsize::new(0));
        let (release, wait_for_release) = mpsc::channel();
        let wait_for_release = Arc::new(Mutex::new(wait_for_release));

        // Act
        runtime.block_on(async {
            let started = tokio::time::Instant::now();
            let opener = tokio::spawn({
                let entered_blocker = Arc::clone(&entered_blocker);
                let retry_queued = Arc::clone(&retry_queued);
                let stop = Arc::clone(&stop);
                let stop_observed = Arc::clone(&stop_observed);
                let attempts = Arc::clone(&attempts);
                async move {
                    let mut signal = std::pin::pin!(stop.notified());
                    let mut polls_after_retry_due = 0;
                    open_with_retry(
                        move || {
                            if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                                let entered_blocker = Arc::clone(&entered_blocker);
                                let wait_for_release = Arc::clone(&wait_for_release);
                                drop(tokio::task::spawn_blocking(move || {
                                    entered_blocker.notify_one();
                                    wait_for_release
                                        .lock()
                                        .unwrap()
                                        .recv_timeout(Duration::from_secs(5))
                                        .expect("release the occupied blocking slot");
                                }));
                                Err(OpenFailure::LeaseHeld(Box::new(lease_error())))
                            } else {
                                Ok(())
                            }
                        },
                        std::pin::pin!(poll_fn(|cx| {
                            if started.elapsed() >= Duration::from_secs(1) {
                                polls_after_retry_due += 1;
                                // The timer and submit checks precede awaiting the queued task.
                                if polls_after_retry_due == 3 {
                                    retry_queued.notify_one();
                                }
                            }
                            signal.as_mut().poll(cx).map(|()| {
                                stop_observed.notify_one();
                                Ok(())
                            })
                        })),
                        Duration::from_secs(2),
                    )
                    .await
                }
            });
            entered_blocker.notified().await;
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_secs(1)).await;
            retry_queued.notified().await;
            tokio::time::advance(Duration::from_secs(2)).await;
            stop.notify_one();
            stop_observed.notified().await;
            release
                .send(())
                .expect("release the blocking slot after stopping");
            let result = opener.await.expect("startup task").expect("server stops");

            // Assert
            assert!(result.is_none());
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
        });
    }
}
