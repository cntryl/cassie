use std::sync::Arc;

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::shutdown::Shutdown;
use crate::transport::tls_identity::{load_acm_tls, ExpiryObserver, ServerTls};
use time::OffsetDateTime;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

tokio::task_local! {
    static QUERY_ADMISSION_SHUTDOWN: Arc<Shutdown>;
}

pub(super) async fn wait_for_query_admission_shutdown() {
    if let Ok(shutdown) = QUERY_ADMISSION_SHUTDOWN.try_with(Arc::clone) {
        shutdown.wait().await;
    } else {
        std::future::pending::<()>().await;
    }
}

/// # Errors
///
/// Returns an error when validation, storage, or execution fails.
pub async fn run(
    addr: String,
    cassie: Arc<Cassie>,
    config: CassieRuntimeConfig,
) -> Result<(), cassie_runtime::CassieError> {
    run_with_shutdown(addr, cassie, config, Arc::new(Shutdown::new())).await
}

/// # Errors
///
/// Returns an error when validation, storage, or execution fails.
pub async fn run_with_shutdown(
    addr: String,
    cassie: Arc<Cassie>,
    config: CassieRuntimeConfig,
    shutdown: Arc<Shutdown>,
) -> Result<(), cassie_runtime::CassieError> {
    config.limits.validate_admission_limits()?;
    if let Ok(requested_address) = addr.parse::<std::net::SocketAddr>() {
        cassie.validate_network_listener(requested_address)?;
        crate::config::validate_pgwire_listener_transport(&config, requested_address)?;
    }
    let tls_config = local_pgwire_tls_config(&config)?;
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| cassie_runtime::CassieError::Execution(e.to_string()))?;
    serve(listener, cassie, config, tls_config, shutdown).await
}

/// Serve an already bound listener, retaining ownership of its assigned port.
///
/// # Errors
///
/// Returns an error when listener configuration or TLS identity validation fails.
pub async fn run_with_listener(
    listener: tokio::net::TcpListener,
    cassie: Arc<Cassie>,
    config: CassieRuntimeConfig,
) -> Result<(), cassie_runtime::CassieError> {
    run_with_listener_and_shutdown(listener, cassie, config, Arc::new(Shutdown::new())).await
}

/// Serve an already bound listener until shutdown is requested.
///
/// The actual bound address receives the same authentication and transport
/// validation as an address bound by [`run_with_shutdown`].
///
/// # Errors
///
/// Returns an error when listener configuration or TLS identity validation fails.
pub async fn run_with_listener_and_shutdown(
    listener: tokio::net::TcpListener,
    cassie: Arc<Cassie>,
    config: CassieRuntimeConfig,
    shutdown: Arc<Shutdown>,
) -> Result<(), cassie_runtime::CassieError> {
    config.limits.validate_admission_limits()?;
    let address = listener
        .local_addr()
        .map_err(|error| cassie_runtime::CassieError::Execution(error.to_string()))?;
    cassie.validate_network_listener(address)?;
    crate::config::validate_pgwire_listener_transport(&config, address)?;
    let tls_config = local_pgwire_tls_config(&config)?;
    serve(listener, cassie, config, tls_config, shutdown).await
}

fn local_pgwire_tls_config(
    config: &CassieRuntimeConfig,
) -> Result<Option<ServerTls>, cassie_runtime::CassieError> {
    crate::config::validate_pgwire_tls_source(config)?;
    if config.pgwire_tls_acm_cert_arn.is_some() {
        return Ok(None);
    }
    crate::pgwire::tls::load_server_config(
        config.pgwire_tls_cert_file.as_deref(),
        config.pgwire_tls_key_file.as_deref(),
        config.pgwire_tls_cert_pem.as_deref(),
        config.pgwire_tls_key_pem.as_deref(),
        config.pgwire_tls_refresh_interval_ms,
    )
}

struct ListenerStartup {
    address: std::net::SocketAddr,
    require_tls: bool,
    iam: Option<Arc<super::iam::Verifier>>,
    tls: Option<ServerTls>,
}

async fn prepare_bound_listener(
    listener: &tokio::net::TcpListener,
    cassie: &Cassie,
    config: &CassieRuntimeConfig,
    tls_config: Option<ServerTls>,
    shutdown: &Shutdown,
) -> Result<Option<ListenerStartup>, cassie_runtime::CassieError> {
    let listen_address = listener
        .local_addr()
        .map_err(|error| cassie_runtime::CassieError::Execution(error.to_string()))?;
    cassie.validate_network_listener(listen_address)?;
    crate::config::validate_pgwire_listener_transport(config, listen_address)?;
    let require_tls =
        !config.allow_insecure_non_loopback_listen && !listen_address.ip().is_loopback();
    let managed_arn = config.pgwire_tls_acm_cert_arn.as_deref();
    let iam = super::iam::configure(
        cassie,
        config,
        tls_config.is_some() || managed_arn.is_some(),
    )?;
    let tls_config = if let Some(arn) = managed_arn {
        tokio::select! {
            biased;
            () = shutdown.wait() => return Ok(None),
            result = load_acm_tls("pgwire", arn, config.pgwire_tls_refresh_interval_ms) => Some(result?),
        }
    } else {
        tls_config
    };
    Ok(Some(ListenerStartup {
        address: listen_address,
        require_tls,
        iam,
        tls: tls_config,
    }))
}

async fn serve(
    listener: tokio::net::TcpListener,
    cassie: Arc<Cassie>,
    config: CassieRuntimeConfig,
    tls_config: Option<ServerTls>,
    shutdown: Arc<Shutdown>,
) -> Result<(), cassie_runtime::CassieError> {
    let Some(startup) =
        prepare_bound_listener(&listener, &cassie, &config, tls_config, &shutdown).await?
    else {
        return Ok(());
    };
    let listen_address = startup.address;
    let require_tls = startup.require_tls;
    let (tls_config, mut expiry) = ExpiryObserver::start(startup.tls, OffsetDateTime::now_utc());
    tracing::info!(target: "pgwire", address = %listen_address, "listening");
    let (admission, handshakes, overflow) = connection_semaphores(&config);
    let mut accept_backoff = std::time::Duration::from_millis(10);
    let mut rejected = 0_u64;
    let mut last_summary = std::time::Instant::now();
    let mut connections = JoinSet::new();

    let outcome = loop {
        tokio::select! {
            biased;
            () = shutdown.wait() => {
                tracing::info!(target: "pgwire", address = %listen_address, "shutdown requested");
                break Ok(());
            }
            Some(joined) = connections.join_next() => observe_connection_exit(&joined),
            () = expiry.tick(OffsetDateTime::now_utc) => {}
            accept = listener.accept() => {
                match accept {
                    Ok((socket, peer)) => {
                        accept_backoff = std::time::Duration::from_millis(10);
                        if let Err(error) = socket.set_nodelay(true) {
                            tracing::debug!(target: "pgwire", %error, "failed to disable TCP Nagle buffering");
                        }
                        // Only the connection cap refuses. A connection under it
                        // that finds every handshake slot busy queues for one.
                        let Ok(permit) = admission.clone().try_acquire_owned() else {
                            cassie.runtime().record_pgwire_admission("connection_saturated");
                            rejected = rejected.saturating_add(1);
                            if last_summary.elapsed() >= std::time::Duration::from_secs(10) {
                                tracing::warn!(target: "pgwire", rejected, "connection admission saturated");
                                last_summary = std::time::Instant::now();
                                rejected = 0;
                            }
                            spawn_overflow_connection(
                                &mut connections,
                                socket,
                                &cassie,
                                (tls_config.clone(), require_tls),
                                config.limits.pgwire_write_timeout_ms,
                                (&overflow, &handshakes),
                                &shutdown,
                            );
                            continue;
                        };
                        cassie.runtime().record_pgwire_admission("connection_admitted");
                        let handshake = try_handshake(&handshakes, &cassie);
                        let handshakes = Arc::clone(&handshakes);
                        let cassie = cassie.clone();
                        let config = config.clone();
                        let tls_config = tls_config.clone();
                        let iam = startup.iam.clone();
                        let shutdown = Arc::clone(&shutdown);
                        connections.spawn(async move {
                            let Some(handshake) = queued_handshake(handshake, handshakes, &cassie, &shutdown).await else {
                                return;
                            };
                            let connection = crate::pgwire::connection::worker_lease::with_drained_connection_lease(
                                permit,
                                crate::pgwire::connection::worker_lease::with_handshake_lease(handshake, Box::pin(crate::pgwire::connection::run_connection_with_iam(
                                    socket,
                                    cassie,
                                    config,
                                    (tls_config, require_tls),
                                    peer.ip(),
                                    iam,
                                    &shutdown,
                                ))),
                            );
                            QUERY_ADMISSION_SHUTDOWN.scope(Arc::clone(&shutdown), connection).await;
                        });
                    }
                    Err(e) => {
                        if !crate::transport::transient_accept_error(&e) {
                            shutdown.request();
                            break Err(cassie_runtime::CassieError::Execution(e.to_string()));
                        }
                        tokio::select! {
                            () = shutdown.wait() => break Ok(()),
                            () = tokio::time::sleep(accept_backoff) => {}
                        }
                        accept_backoff = (accept_backoff * 2).min(std::time::Duration::from_secs(1));
                    }
                }
            }
        }
    };

    drop(listener);
    while let Some(joined) = connections.join_next().await {
        observe_connection_exit(&joined);
    }
    outcome
}

/// A free pending-handshake slot, recording saturation when there is none.
fn try_handshake(
    handshakes: &Arc<Semaphore>,
    cassie: &Cassie,
) -> Option<tokio::sync::OwnedSemaphorePermit> {
    let handshake = Arc::clone(handshakes).try_acquire_owned().ok();
    if handshake.is_none() {
        cassie
            .runtime()
            .record_pgwire_admission("handshake_saturated");
    }
    handshake
}

/// The connection's pending-handshake slot: the one taken at accept, or one
/// it waits for until the handshake timeout or shutdown. Waiting connections
/// already hold a connection slot, so the connection cap bounds them.
async fn queued_handshake(
    taken: Option<tokio::sync::OwnedSemaphorePermit>,
    handshakes: Arc<Semaphore>,
    cassie: &Cassie,
    shutdown: &Shutdown,
) -> Option<tokio::sync::OwnedSemaphorePermit> {
    if taken.is_some() {
        return taken;
    }
    let waited = tokio::select! {
        biased;
        () = shutdown.wait() => return None,
        waited = tokio::time::timeout(
            crate::pgwire::connection::PGWIRE_HANDSHAKE_TIMEOUT,
            handshakes.acquire_owned(),
        ) => waited,
    };
    if let Ok(Ok(handshake)) = waited {
        cassie
            .runtime()
            .record_pgwire_admission("handshake_queued_admitted");
        Some(handshake)
    } else {
        cassie
            .runtime()
            .record_pgwire_admission("handshake_timeout");
        None
    }
}

fn observe_connection_exit(joined: &Result<(), tokio::task::JoinError>) {
    if let Err(error) = joined {
        tracing::error!(target: "pgwire", %error, "connection task failed");
    }
}

fn spawn_overflow_connection(
    connections: &mut JoinSet<()>,
    socket: tokio::net::TcpStream,
    cassie: &Arc<Cassie>,
    (tls, require_tls): (Option<Arc<rustls::ServerConfig>>, bool),
    write_timeout_ms: u64,
    (overflow, handshakes): (&Arc<Semaphore>, &Arc<Semaphore>),
    shutdown: &Arc<Shutdown>,
) {
    let Ok(permit) = Arc::clone(overflow).try_acquire_owned() else {
        cassie
            .runtime()
            .record_pgwire_admission("overflow_saturated");
        return;
    };
    cassie
        .runtime()
        .record_pgwire_admission("overflow_admitted");
    let guard = cassie.runtime().begin_overflow(true);
    let cassie = Arc::clone(cassie);
    let write_timeout = std::time::Duration::from_millis(write_timeout_ms);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let handshakes = Arc::clone(handshakes);
    let shutdown = Arc::clone(shutdown);
    connections.spawn(async move {
        let _permit = permit;
        let _guard = guard;
        tokio::select! {
            biased;
            () = shutdown.wait() => {}
            () = crate::pgwire::connection::reject_too_many_connections(
                socket, cassie, tls, require_tls, write_timeout, deadline, handshakes,
            ) => {}
        }
    });
}

fn connection_semaphores(
    config: &CassieRuntimeConfig,
) -> (Arc<Semaphore>, Arc<Semaphore>, Arc<Semaphore>) {
    (
        Arc::new(Semaphore::new(config.limits.pgwire_max_connections.max(1))),
        Arc::new(Semaphore::new(
            config.limits.pgwire_max_pending_handshakes.max(1),
        )),
        Arc::new(Semaphore::new(
            config.limits.pgwire_max_overflow_connections.max(1),
        )),
    )
}

#[cfg(test)]
mod admission_tests;
#[cfg(test)]
mod shutdown_tests;
