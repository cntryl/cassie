use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::shutdown::Shutdown;
use crate::transport::tls_identity::{load_acm_tls, ExpiryObserver, ServerTls};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use time::OffsetDateTime;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task;
use tokio_rustls::TlsAcceptor;

use crate::app::{Cassie, CassieError};
use crate::rest::static_files::AdminUiStaticFiles;
use crate::runtime::QueryCancellationHandle;

use super::{
    record_rest_error, route, too_many_connections_response, MAX_REST_HEADER_BYTES,
    REST_HEADER_READ_TIMEOUT, REST_REQUEST_TIMEOUT,
};

#[cfg(test)]
pub(super) mod lifecycle_test_hooks;

const REST_TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) async fn run_server(
    addr: String,
    cassie: Cassie,
    shutdown: Arc<Shutdown>,
    admin_ui_dir: PathBuf,
) -> Result<(), CassieError> {
    let listen: SocketAddr = addr.parse().map_err(|error| {
        CassieError::Execution(format!("invalid rest address '{addr}': {error}"))
    })?;
    let tls_config = local_rest_tls_config(&cassie)?;
    let listener = TcpListener::bind(&listen)
        .await
        .map_err(|error| CassieError::Execution(error.to_string()))?;
    let oidc = super::Oidc::from_env(&cassie)?;
    serve(listener, cassie, shutdown, admin_ui_dir, tls_config, oidc).await
}

pub(super) async fn run_bound_server(
    listener: TcpListener,
    cassie: Cassie,
    shutdown: Arc<Shutdown>,
    admin_ui_dir: PathBuf,
) -> Result<(), CassieError> {
    let tls_config = local_rest_tls_config(&cassie)?;
    let oidc = super::Oidc::from_env(&cassie)?;
    serve(listener, cassie, shutdown, admin_ui_dir, tls_config, oidc).await
}

#[cfg(test)]
pub(in crate::rest) async fn run_oidc_test_listener(
    listener: TcpListener,
    cassie: Cassie,
    oidc: Arc<super::Oidc>,
) -> Result<(), CassieError> {
    serve(
        listener,
        cassie,
        Arc::new(Shutdown::new()),
        super::default_admin_ui_dir(),
        None,
        Some(oidc),
    )
    .await
}

fn local_rest_tls_config(cassie: &Cassie) -> Result<Option<ServerTls>, CassieError> {
    let options = cassie.rest_tls_options();
    if options.acm_cert_arn.is_some() {
        return Ok(None);
    }
    crate::rest::tls::load_server_config(
        options.certificate_path,
        options.private_key_path,
        options.certificate_pem,
        options.private_key_pem,
        options.refresh_interval_ms,
    )
}

async fn serve(
    listener: TcpListener,
    cassie: Cassie,
    shutdown: Arc<Shutdown>,
    admin_ui_dir: PathBuf,
    tls_config: Option<ServerTls>,
    oidc: Option<Arc<super::Oidc>>,
) -> Result<(), CassieError> {
    let actual_addr = listener
        .local_addr()
        .map_err(|error| CassieError::Execution(error.to_string()))?;
    cassie.validate_rest_network_listener(actual_addr)?;
    let options = cassie.rest_tls_options();
    let tls_config = if let Some(arn) = options.acm_cert_arn {
        tokio::select! {
            biased;
            () = shutdown.wait() => return Ok(()),
            result = load_acm_tls("rest", arn, options.refresh_interval_ms) => Some(result?),
        }
    } else {
        tls_config
    };
    let (tls_config, mut expiry) = ExpiryObserver::start(tls_config, OffsetDateTime::now_utc());
    let (admission, handshakes, overflow) = connection_semaphores(&cassie);
    let cassie = Arc::new(cassie);
    let admin_ui = Arc::new(AdminUiStaticFiles::new(admin_ui_dir));
    let mut accept_backoff = Duration::from_millis(10);
    let mut rejected = 0_u64;
    let mut last_summary = Instant::now();

    loop {
        tokio::select! {
            biased;
            () = shutdown.wait() => {
                tracing::info!(target: "rest", address = %actual_addr, "shutdown requested");
                break;
            }
            () = expiry.tick(OffsetDateTime::now_utc) => {}
            accept = listener.accept() => {
                let (stream, peer) = match accept {
                    Ok(accepted) => { accept_backoff = Duration::from_millis(10); accepted }
                    Err(error) => {
                        if !crate::transport::transient_accept_error(&error) {
                            return Err(CassieError::Execution(error.to_string()));
                        }
                        tokio::select! {
                            () = shutdown.wait() => break,
                            () = tokio::time::sleep(accept_backoff) => {}
                        }
                        accept_backoff = (accept_backoff * 2).min(Duration::from_secs(1));
                        continue;
                    }
                };
                let permit = admission.clone().try_acquire_owned();
                let handshake = if tls_config.is_some() {
                    handshakes.clone().try_acquire_owned().map(Some)
                } else { Ok(None) };
                if permit.is_err() { cassie.runtime().record_rest_admission("connection_saturated"); }
                if handshake.is_err() { cassie.runtime().record_rest_admission("handshake_saturated"); }
                let (Ok(permit), Ok(handshake)) = (permit, handshake) else {
                    rejected = rejected.saturating_add(1);
                    if last_summary.elapsed() >= Duration::from_secs(10) {
                        tracing::warn!(target: "rest", rejected, "connection admission saturated");
                        last_summary = Instant::now();
                        rejected = 0;
                    }
                    let write_timeout = Duration::from_millis(
                        cassie.runtime().limits().rest_write_timeout_ms,
                    );
                    let rejection_tls_config = tls_config.clone();
                    if let Ok(overflow_permit) = overflow.clone().try_acquire_owned() {
                        cassie.runtime().record_rest_admission("overflow_admitted");
                        spawn_admission_rejection(
                            stream, rejection_tls_config, write_timeout,
                            Arc::clone(&handshakes), cassie.runtime().clone(), overflow_permit,
                        );
                    } else {
                        cassie.runtime().record_rest_admission("overflow_saturated");
                    }
                    continue;
                };
                cassie.runtime().record_rest_admission("connection_admitted");
                let cassie = Arc::clone(&cassie);
                let admin_ui = Arc::clone(&admin_ui);
                let tls_config = tls_config.clone();
                let oidc = oidc.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Some(config) = tls_config {
                        serve_tls_application(stream, config, handshake, cassie, admin_ui, peer.ip(), oidc).await;
                    } else {
                        serve_application(stream, cassie, admin_ui, false, peer.ip(), oidc).await;
                    }
                });
            }
        }
    }

    Ok(())
}

async fn serve_tls_application(
    stream: tokio::net::TcpStream,
    config: Arc<rustls::ServerConfig>,
    handshake: Option<tokio::sync::OwnedSemaphorePermit>,
    cassie: Arc<Cassie>,
    admin_ui: Arc<AdminUiStaticFiles>,
    peer_ip: std::net::IpAddr,
    oidc: Option<Arc<super::Oidc>>,
) {
    let outcome = tokio::time::timeout(
        REST_TLS_HANDSHAKE_TIMEOUT,
        TlsAcceptor::from(config).accept(stream),
    )
    .await;
    drop(handshake);
    cassie.runtime().record_rest_admission("handshake_finished");
    match outcome {
        Ok(Ok(stream)) => {
            serve_application(stream, cassie, admin_ui, true, peer_ip, oidc).await;
        }
        Ok(Err(error)) => {
            tracing::debug!(%error, "rest TLS handshake rejected");
        }
        Err(_) => {
            cassie.runtime().record_rest_admission("handshake_timeout");
            tracing::debug!("rest TLS handshake timed out");
        }
    }
}

fn connection_semaphores(cassie: &Cassie) -> (Arc<Semaphore>, Arc<Semaphore>, Arc<Semaphore>) {
    let limits = cassie.runtime().limits();
    (
        Arc::new(Semaphore::new(limits.rest_max_connections.max(1))),
        Arc::new(Semaphore::new(
            limits.rest_max_pending_tls_handshakes.max(1),
        )),
        Arc::new(Semaphore::new(limits.rest_max_overflow_connections.max(1))),
    )
}

fn spawn_admission_rejection(
    stream: tokio::net::TcpStream,
    tls_config: Option<Arc<rustls::ServerConfig>>,
    write_timeout: Duration,
    handshakes: Arc<Semaphore>,
    runtime: Arc<crate::runtime::RuntimeState>,
    overflow_permit: tokio::sync::OwnedSemaphorePermit,
) {
    let overflow_guard = runtime.begin_overflow(false);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    tokio::spawn(async move {
        let _permit = overflow_permit;
        let _guard = overflow_guard;
        serve_admission_rejection_until(
            stream,
            tls_config,
            write_timeout,
            handshakes,
            runtime,
            deadline,
        )
        .await;
    });
}

async fn serve_admission_rejection_until(
    stream: tokio::net::TcpStream,
    tls_config: Option<Arc<rustls::ServerConfig>>,
    write_timeout: Duration,
    handshakes: Arc<Semaphore>,
    runtime: Arc<crate::runtime::RuntimeState>,
    deadline: tokio::time::Instant,
) {
    if !crate::transport::run_before_deadline(
        deadline,
        serve_admission_rejection(stream, tls_config, write_timeout, handshakes),
    )
    .await
    {
        runtime.record_rest_admission("overflow_timeout");
    }
}

async fn serve_admission_rejection(
    stream: tokio::net::TcpStream,
    tls_config: Option<Arc<rustls::ServerConfig>>,
    write_timeout: Duration,
    handshakes: Arc<Semaphore>,
) {
    if let Some(config) = tls_config {
        let Ok(handshake_permit) = handshakes.acquire_owned().await else {
            return;
        };
        match TlsAcceptor::from(config).accept(stream).await {
            Ok(stream) => {
                drop(handshake_permit);
                serve_rejection(stream, write_timeout).await;
            }
            Err(error) => tracing::debug!(%error, "rest TLS admission rejection failed"),
        }
    } else {
        serve_rejection(stream, write_timeout).await;
    }
}

async fn serve_rejection<S>(stream: S, write_timeout: Duration)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(|_request: Request<hyper::body::Incoming>| async {
        Ok::<_, Infallible>(too_many_connections_response())
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(REST_HEADER_READ_TIMEOUT)
        .max_buf_size(MAX_REST_HEADER_BYTES)
        .serve_connection(
            TokioIo::new(crate::transport::TimedWriteTransport::new(
                stream,
                write_timeout,
            )),
            service,
        )
        .await;
    if let Err(error) = connection {
        tracing::debug!(%error, "rest admission rejection connection error");
    }
}

async fn serve_application<S>(
    stream: S,
    cassie: Arc<Cassie>,
    admin_ui: Arc<AdminUiStaticFiles>,
    secure_transport: bool,
    peer_ip: std::net::IpAddr,
    oidc: Option<Arc<super::Oidc>>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let write_timeout = Duration::from_millis(cassie.runtime().limits().rest_write_timeout_ms);
    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
        let cassie = Arc::clone(&cassie);
        let admin_ui = Arc::clone(&admin_ui);
        let oidc = oidc.clone();
        async move {
            route(
                request,
                cassie,
                admin_ui,
                secure_transport,
                peer_ip,
                oidc.as_deref(),
            )
            .await
        }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(REST_HEADER_READ_TIMEOUT)
        .max_buf_size(MAX_REST_HEADER_BYTES)
        .serve_connection(
            TokioIo::new(crate::transport::TimedWriteTransport::new(
                stream,
                write_timeout,
            )),
            service,
        )
        .await;
    if let Err(error) = connection {
        tracing::warn!(%error, "rest connection error");
    }
}

#[derive(Clone)]
pub(in crate::rest) struct RestRequestExecution {
    cancellation: QueryCancellationHandle,
    deadline: Instant,
}

impl RestRequestExecution {
    #[must_use]
    pub(in crate::rest) fn new(timeout: Duration) -> Self {
        Self::with_cancellation(timeout, QueryCancellationHandle::new())
    }

    #[must_use]
    pub(super) fn with_cancellation(
        timeout: Duration,
        cancellation: QueryCancellationHandle,
    ) -> Self {
        let now = Instant::now();
        Self {
            cancellation,
            deadline: now.checked_add(timeout).unwrap_or(now),
        }
    }

    pub(in crate::rest) async fn run_blocking<T>(
        &self,
        cassie: Arc<Cassie>,
        operation_name: &'static str,
        operation: impl FnOnce(Arc<Cassie>, &QueryCancellationHandle) -> Result<T, CassieError>
            + Send
            + 'static,
    ) -> Result<T, RestBlockingError>
    where
        T: Send + 'static,
    {
        self.run_blocking_observed(cassie, operation_name, operation, || {})
            .await
    }

    pub(super) async fn run_blocking_observed<T>(
        &self,
        cassie: Arc<Cassie>,
        operation_name: &'static str,
        operation: impl FnOnce(Arc<Cassie>, &QueryCancellationHandle) -> Result<T, CassieError>
            + Send
            + 'static,
        queued: impl FnOnce() + Send,
    ) -> Result<T, RestBlockingError>
    where
        T: Send + 'static,
    {
        let worker_permit = cassie.runtime().try_begin_rest_worker().ok_or_else(|| {
            RestBlockingError::Engine(CassieError::Execution(
                "REST worker capacity exhausted".into(),
            ))
        })?;
        self.run_blocking_with_permit(cassie, operation_name, operation, queued, worker_permit)
            .await
    }

    async fn run_blocking_with_permit<T>(
        &self,
        cassie: Arc<Cassie>,
        operation_name: &'static str,
        operation: impl FnOnce(Arc<Cassie>, &QueryCancellationHandle) -> Result<T, CassieError>
            + Send
            + 'static,
        queued: impl FnOnce() + Send,
        worker_permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<T, RestBlockingError>
    where
        T: Send + 'static,
    {
        let runtime = cassie.runtime().clone();
        let started_at = Instant::now();
        let auth_permit = if operation_name == "rest_auth_login" {
            Some(runtime.try_begin_password_auth().ok_or_else(|| {
                RestBlockingError::Engine(CassieError::Execution(
                    "password authentication capacity exhausted".into(),
                ))
            })?)
        } else {
            None
        };
        runtime.record_rest_boundary_started(operation_name);

        let cancellation = self.cancellation.clone();
        let worker_cancellation = cancellation.clone();
        let absolute_deadline = self.deadline;
        #[cfg(test)]
        let lifecycle_test_hooks::Probe {
            deadline: test_deadline,
            timer: test_timer,
            before: test_before,
            after: test_after,
        } = lifecycle_test_hooks::take(operation_name);
        #[cfg(test)]
        let absolute_deadline = test_deadline.unwrap_or(absolute_deadline);
        let mut worker = task::spawn_blocking(move || {
            let _worker_permit = worker_permit;
            let _auth_permit = auth_permit;
            let _publication_controls =
                crate::midge::adapter::PublicationControlScope::enter_for_rest(
                    &worker_cancellation,
                    absolute_deadline,
                );
            #[cfg(test)]
            if let Some(before) = test_before {
                before(&worker_cancellation)?;
            }
            cassie.check_storage_recovery_required()?;
            #[cfg(test)]
            if let Some(after) = test_after {
                let result = operation(cassie, &worker_cancellation);
                after(&worker_cancellation);
                return result;
            }
            operation(cassie, &worker_cancellation)
        });
        queued();
        let deadline = tokio::time::Instant::from_std(self.deadline);
        // Cancels the worker if hyper drops this future when the client disconnects.
        let mut disconnect = CancelOnDrop(Some(cancellation.clone()));

        tokio::select! {
            result = &mut worker => {
                disconnect.0 = None;
                finish_worker(
                    &runtime,
                    operation_name,
                    started_at,
                    result,
                    false,
                )
            }
            () = async {
                #[cfg(test)]
                if let Some(test_timer) = test_timer {
                    test_timer.await.expect("release the HTTP timer");
                    return;
                }
                tokio::time::sleep_until(deadline).await;
            } => {
                disconnect.0 = None;
                runtime.record_rest_admission("worker_timeout");
                cancellation.cancel();
                finish_worker(
                    &runtime,
                    operation_name,
                    started_at,
                    worker.await,
                    true,
                )
            }
        }
    }
}

struct CancelOnDrop(Option<QueryCancellationHandle>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(cancellation) = &self.0 {
            cancellation.cancel();
        }
    }
}

pub(super) async fn run_rest_blocking_route<T>(
    cassie: Arc<Cassie>,
    method: &Method,
    path: &str,
    started_at: Instant,
    operation_name: &'static str,
    operation: impl FnOnce(Arc<Cassie>) -> Result<T, CassieError> + Send + 'static,
) -> Result<T, (StatusCode, String)>
where
    T: Send + 'static,
{
    run_rest_blocking_route_controlled(
        cassie,
        method,
        path,
        started_at,
        operation_name,
        move |cassie, _cancellation| operation(cassie),
    )
    .await
}

pub(super) async fn run_rest_blocking_route_controlled<T>(
    cassie: Arc<Cassie>,
    method: &Method,
    path: &str,
    started_at: Instant,
    operation_name: &'static str,
    operation: impl FnOnce(Arc<Cassie>, &QueryCancellationHandle) -> Result<T, CassieError>
        + Send
        + 'static,
) -> Result<T, (StatusCode, String)>
where
    T: Send + 'static,
{
    RestRequestExecution::new(REST_REQUEST_TIMEOUT)
        .run_blocking(Arc::clone(&cassie), operation_name, operation)
        .await
        .map_err(|error| match error {
            RestBlockingError::Engine(error) => {
                record_rest_error(&cassie, method.as_str(), path, started_at, &error)
            }
            RestBlockingError::TimedOut => {
                cassie.runtime().record_rest_request(
                    method.as_str(),
                    path,
                    StatusCode::REQUEST_TIMEOUT.as_u16(),
                    started_at.elapsed(),
                );
                (
                    StatusCode::REQUEST_TIMEOUT,
                    "REST request timed out".to_string(),
                )
            }
        })
}

pub(super) async fn run_rest_blocking_route_with_cancellation(
    cassie: Arc<Cassie>,
    method: &Method,
    path: &str,
    started_at: Instant,
    operation_name: &'static str,
    cancellation: (
        QueryCancellationHandle,
        bool,
        Option<crate::rest::query_operations::Registration>,
    ),
    operation: impl FnOnce(
            Arc<Cassie>,
            &QueryCancellationHandle,
        ) -> Result<hyper::Response<super::RestBody>, CassieError>
        + Send
        + 'static,
) -> Result<hyper::Response<super::RestBody>, (StatusCode, String)> {
    let (cancellation, admitted_error_response, registration) = cancellation;
    let execution = RestRequestExecution::with_cancellation(REST_REQUEST_TIMEOUT, cancellation);
    let permit = cassie.runtime().try_begin_rest_worker();
    let result = match permit {
        None => {
            if let Some(registration) = registration {
                registration.reject_before_worker();
            }
            Err(RestBlockingError::Engine(CassieError::Execution(
                "REST worker capacity exhausted".into(),
            )))
        }
        Some(permit) => {
            let worker_cassie = Arc::clone(&cassie);
            let worker = async move {
                execution
                    .run_blocking_with_permit(
                        worker_cassie,
                        operation_name,
                        operation,
                        || {},
                        permit,
                    )
                    .await
            };
            match registration {
                Some(registration) => registration
                    .finish_after_worker(worker)
                    .await
                    .unwrap_or_else(|error| {
                        Err(RestBlockingError::Engine(CassieError::StorageRetryable(
                            format!("rest query operation completion failed: {error}").into(),
                        )))
                    }),
                None => worker.await,
            }
        }
    };
    match result {
        Ok(response) => Ok(response),
        Err(RestBlockingError::Engine(error)) => {
            if let (true, CassieError::OwnedNumericLiteral(diagnostic)) =
                (admitted_error_response, &error)
            {
                return super::owned_error_response::numeric_error_response(diagnostic).map_err(
                    |error| record_rest_error(&cassie, method.as_str(), path, started_at, &error),
                );
            }
            Err(record_rest_error(
                &cassie,
                method.as_str(),
                path,
                started_at,
                &error,
            ))
        }
        Err(RestBlockingError::TimedOut) => {
            cassie.runtime().record_rest_request(
                method.as_str(),
                path,
                StatusCode::REQUEST_TIMEOUT.as_u16(),
                started_at.elapsed(),
            );
            Err((
                StatusCode::REQUEST_TIMEOUT,
                "REST request timed out".to_string(),
            ))
        }
    }
}

#[derive(Debug)]
pub(in crate::rest) enum RestBlockingError {
    Engine(CassieError),
    TimedOut,
}

fn finish_worker<T>(
    runtime: &crate::runtime::RuntimeState,
    operation_name: &'static str,
    started_at: Instant,
    result: Result<Result<T, CassieError>, task::JoinError>,
    deadline_fired: bool,
) -> Result<T, RestBlockingError> {
    match result {
        Ok(Ok(value)) => {
            runtime.record_rest_boundary_completed(operation_name, started_at.elapsed());
            Ok(value)
        }
        Ok(Err(CassieError::QueryCanceled | CassieError::DeadlineExceeded)) if deadline_fired => {
            runtime.record_rest_boundary_error(operation_name, started_at.elapsed());
            Err(RestBlockingError::TimedOut)
        }
        Ok(Err(error)) => {
            if matches!(error, CassieError::AuthenticationRateLimited) {
                runtime.record_rest_admission("authentication_throttled");
            }
            runtime.record_rest_boundary_error(operation_name, started_at.elapsed());
            Err(RestBlockingError::Engine(error))
        }
        Err(error) => {
            runtime.record_rest_boundary_join_failed(operation_name, started_at.elapsed());
            Err(RestBlockingError::Engine(CassieError::StorageRetryable(
                format!("rest blocking boundary '{operation_name}' failed: {error}").into(),
            )))
        }
    }
}

#[cfg(test)]
#[path = "request_execution/tests.rs"]
mod tests;
