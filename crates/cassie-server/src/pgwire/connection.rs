use std::io;
use std::net::IpAddr;
use std::str;
use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
mod disjoint_setup_tests;
#[cfg(test)]
mod wire_failure_boundary_tests;
#[cfg(test)]
mod wire_failure_test_hooks;
#[cfg(test)]
#[path = "connection/wire_lifecycle_tests.rs"]
mod wire_lifecycle_tests;

use tokio::io::{split, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::pgwire::protocol::{ReadyState, WireError};
use crate::transport::TimedWriteTransport;
use cassie_runtime::CassieError;

const PROTOCOL_MAJOR_3: i32 = 3;
/// Newest protocol 3 minor version Cassie speaks (3.2).
const NEWEST_PROTOCOL_MINOR: i32 = 2;
/// First minor version whose cancel keys are longer than four bytes.
const LONG_CANCEL_KEY_MINOR: i32 = 2;
const SSL_REQUEST_CODE: i32 = 80_877_103;
const GSSENC_REQUEST_CODE: i32 = 80_877_104;
const CANCEL_REQUEST_CODE: i32 = 80_877_102;
const MIN_STARTUP_MESSAGE_BYTES: usize = 8;
const PASSWORD_MESSAGE_TAG: u8 = b'p';
const MAX_FRONTEND_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_STARTUP_MESSAGE_BYTES: usize = 64 * 1024;
pub(crate) const PGWIRE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(test)]
#[path = "connection/idle_portal_snapshot_tests.rs"]
mod idle_portal_snapshot_tests;

#[path = "connection/blocking.rs"]
mod blocking;
#[path = "connection/codecs.rs"]
mod codecs;
#[path = "connection/copy.rs"]
mod copy;
#[path = "connection/errors.rs"]
mod errors;
#[path = "connection/extended.rs"]
mod extended;
mod failure_event;
mod failure_fingerprint;
mod idle_timeout;
mod overflow;
pub(crate) use overflow::reject_too_many_connections;
mod portal_reads;
#[path = "connection/readers.rs"]
mod readers;
mod response_buffer;
mod response_write;
#[path = "connection/result_frames.rs"]
mod result_frames;
mod server_stop;
#[path = "connection/simple_execution.rs"]
mod simple_execution;
#[path = "connection/simple_frontend.rs"]
mod simple_frontend;
use simple_frontend::handle_simple_query;
#[path = "connection/simple_query.rs"]
mod simple_query;
#[path = "connection/sorted_portal.rs"]
mod sorted_portal;
#[path = "connection/startup_params.rs"]
mod startup_params;
#[path = "connection/state.rs"]
mod state;
mod statement_trace;
#[cfg(test)]
#[path = "connection/tests.rs"]
mod tests;
mod trace_parent;
#[path = "connection/transactions.rs"]
mod transactions;
#[path = "connection/transport.rs"]
mod transport;
#[path = "connection/transport_close.rs"]
mod transport_close;
#[cfg(feature = "replay-benchmark-observation")]
#[path = "connection/wire_cycle.rs"]
mod wire_cycle;
pub(crate) mod worker_lease;
#[path = "connection/writers.rs"]
mod writers;

#[path = "connection/frontend_input.rs"]
mod frontend_input;

use blocking::run_pgwire_blocking;
use errors::{cassie_pg_error, PgWireError, PgWireSeverity};
use frontend_input::{DispatchAdmission, PgwireReader};
#[cfg(test)]
use readers::read_frontend_message_after_tag;
use readers::{
    read_accounted_frontend_message, read_frontend_message, read_frontend_tag,
    read_password_message, read_startup_frame, FrontendReadError,
};
use startup_params::{
    apply_startup_parameters, replication_mode, validate_startup_parameters, ReplicationMode,
};
use state::{
    DescribeTarget, FrontendMessage, HandshakeError, HandshakeState, SessionState, StartupFrame,
    StartupPacket,
};
use transport::PgwireTransport;

type SocketReader =
    BufReader<tokio::io::ReadHalf<crate::transport::TimedWriteTransport<PgwireTransport>>>;
#[cfg(test)]
use writers::write_simple_query_result;
use writers::{
    write_auth_cleartext, write_auth_ok, write_backend_key_data, write_copy_data, write_copy_done,
    write_copy_in_response, write_copy_out_response, write_empty_query_response,
    write_error_response, write_negotiate_protocol_version, write_notice_response,
    write_parameter_statuses, write_ready_for_query,
};

pub(crate) fn benchmark_encode_data_row(
    row: &[crate::types::Value],
    columns: &[cassie_runtime::ColumnMeta],
    result_formats: &[i16],
) -> io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    writers::append_data_row_frame(&mut frame, row, columns, result_formats, &[])?;
    Ok(frame)
}

pub(crate) fn benchmark_decode_frontend(tag: u8, payload: Vec<u8>) -> Result<usize, String> {
    let payload_len = payload.len();
    let (message, consumed) =
        readers::decode_frontend_message(tag, payload).map_err(|error| format!("{error:?}"))?;
    if consumed != payload_len {
        return Err("frontend benchmark frame was not fully consumed".to_string());
    }
    std::hint::black_box(message);
    Ok(consumed)
}

pub(crate) fn benchmark_decode_parameter(
    parameter: &[u8],
    format: i16,
    oid: i32,
) -> Result<crate::types::Value, String> {
    extended::benchmark_decode_parameter(parameter, format, oid)
}

pub async fn run_connection(
    socket: TcpStream,
    cassie: Arc<Cassie>,
    config: CassieRuntimeConfig,
    tls_config: Option<Arc<rustls::ServerConfig>>,
    require_tls: bool,
    peer_ip: IpAddr,
) {
    let Ok(iam) = super::iam::configure(&cassie, &config, tls_config.is_some()) else {
        return;
    };
    Box::pin(worker_lease::with_backend(run_connection_with_iam(
        socket,
        cassie,
        config,
        (tls_config, require_tls),
        peer_ip,
        iam,
        &crate::shutdown::Shutdown::new(),
    )))
    .await;
}

pub(super) async fn run_connection_with_iam(
    socket: TcpStream,
    cassie: Arc<Cassie>,
    config: CassieRuntimeConfig,
    tls: (Option<Arc<rustls::ServerConfig>>, bool),
    peer_ip: IpAddr,
    iam: Option<Arc<super::iam::Verifier>>,
    shutdown: &crate::shutdown::Shutdown,
) {
    let (tls_config, require_tls) = tls;
    let runtime = cassie.runtime().clone();
    let _session_guard = runtime.begin_pgwire_session();
    let transport = tokio::select! {
        biased;
        () = shutdown.wait() => return,
        transport = tokio::time::timeout(
            PGWIRE_HANDSHAKE_TIMEOUT,
            PgwireTransport::negotiate(socket, tls_config),
        ) => transport,
    };
    let transport = match transport {
        Ok(Ok(transport)) => transport,
        Ok(Err(_)) => return,
        Err(_) => {
            runtime.record_pgwire_admission("handshake_timeout");
            return;
        }
    };
    let tls = transport.is_tls();
    if require_tls && !tls {
        return;
    }
    let mut transport_close = transport.close_observer();
    let write_timeout = Duration::from_millis(config.limits.pgwire_write_timeout_ms);
    let (read_half, write_half) = split(TimedWriteTransport::new(transport, write_timeout));
    let mut write_half = response_buffer::buffered(write_half);
    let mut reader = BufReader::new(read_half);
    let mut state = SessionState::for_runtime(&runtime);
    state.peer_ip = Some(peer_ip);
    let mut handshake_state = HandshakeState::AwaitStartup;

    loop {
        let handshake = async {
            match handshake_state {
                HandshakeState::AwaitStartup => {
                    handshake_with_timeout(
                        &runtime,
                        handle_startup(
                            cassie.clone(),
                            &runtime,
                            &mut reader,
                            &mut write_half,
                            &mut state,
                            iam.as_ref().map(|_| tls),
                        ),
                    )
                    .await
                }
                HandshakeState::AwaitPassword { user, database } => {
                    let iam = iam
                        .as_deref()
                        .filter(|_| cassie.is_workload_pgwire_selector(&user));
                    handshake_with_timeout(
                        &runtime,
                        handle_password(
                            cassie.clone(),
                            &runtime,
                            &mut reader,
                            &mut write_half,
                            &mut state,
                            PasswordAuthContext {
                                user,
                                database,
                                peer_ip,
                                iam,
                            },
                            transport_close.wait(),
                        ),
                    )
                    .await
                }
                HandshakeState::Ready => unreachable!("ready dispatch follows authentication"),
            }
        };
        let state_result = tokio::select! {
            biased;
            () = shutdown.wait() => break,
            step = Box::pin(handshake) => step,
        };

        match state_result {
            ConnectionStep::Continue(HandshakeState::Ready) => {
                worker_lease::release_handshake();
                Box::pin(serve_ready(
                    cassie,
                    reader,
                    transport_close,
                    &mut write_half,
                    state,
                    shutdown,
                ))
                .await;
                return;
            }
            ConnectionStep::Continue(next_state) => handshake_state = next_state,
            ConnectionStep::Break => break,
        }
    }

    state.cleanup_pgwire_objects(&runtime);
}

async fn serve_ready(
    cassie: Arc<Cassie>,
    socket: SocketReader,
    transport_close: transport_close::TransportClose,
    write_half: &mut (impl AsyncWrite + Unpin),
    mut state: SessionState,
    shutdown: &crate::shutdown::Shutdown,
) {
    let Some(registration) = state.backend_registration.as_ref() else {
        state.cleanup_pgwire_objects(cassie.runtime());
        return;
    };
    let notify_disconnect = registration.transport_disconnect_notifier();
    let disconnected = std::sync::atomic::AtomicBool::new(false);
    let admission = DispatchAdmission::new(shutdown, &disconnected);
    let (source, sink) = tokio::io::duplex(frontend_input::LOOK_AHEAD_BYTES);
    // The bounded pipe supplies look-ahead. This buffer only peeks at the next tag.
    let mut reader = BufReader::with_capacity(1, source);
    let dispatch = dispatch_session(&cassie, (&mut reader, &admission), write_half, state);
    tokio::pin!(dispatch);
    tokio::select! {
        biased;
        () = frontend_input::read_ahead(socket, sink, transport_close) => {
            disconnected.store(true, std::sync::atomic::Ordering::Relaxed);
            notify_disconnect();
            dispatch.await;
        }
        () = &mut dispatch => {}
    }
}

/// Answers the messages of a session until it ends.
async fn dispatch_session(
    cassie: &Arc<Cassie>,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
    mut state: SessionState,
) {
    let mut awaiting_sync = false;
    while let ConnectionStep::Continue(_) = Box::pin(handle_ready(
        Arc::clone(cassie),
        cassie.runtime(),
        (reader, admission),
        write_half,
        &mut state,
        &mut awaiting_sync,
    ))
    .await
    {}
    #[cfg(feature = "replay-benchmark-observation")]
    wire_cycle::abandon(&mut state.wire_cycle, cassie.runtime());
    // Rolls back an open transaction, so that nobody who waits for it waits for this client.
    state.cleanup_pgwire_objects(cassie.runtime());
    drop(state);
    let _ = run_pgwire_blocking(Arc::clone(cassie), "pgwire_temporary_tables", |cassie| {
        cassie.drop_abandoned_temporary_tables();
        Ok(())
    })
    .await;
    if admission.refused() {
        server_stop::end_session(reader, write_half).await;
    }
}

#[cfg(debug_assertions)]
#[doc(hidden)]
/// Arms a one-shot retryable pgwire boundary failure for integration tests.
///
/// # Panics
///
/// Panics if the internal test hook registry is poisoned.
pub fn arm_next_pgwire_blocking_retryable_failure_for_test(
    cassie: &Cassie,
    message: impl Into<String>,
) {
    blocking::arm_next_retryable_failure_for_test(cassie, message);
}

enum ConnectionStep {
    Continue(HandshakeState),
    Break,
}

async fn handshake_with_timeout(
    runtime: &crate::runtime::RuntimeState,
    operation: impl std::future::Future<Output = ConnectionStep>,
) -> ConnectionStep {
    if let Ok(step) = tokio::time::timeout(PGWIRE_HANDSHAKE_TIMEOUT, operation).await {
        step
    } else {
        runtime.record_pgwire_admission("handshake_timeout");
        ConnectionStep::Break
    }
}

/// Validates a protocol 3 startup packet, negotiates its protocol version and
/// records it on the session state. Returns `false` after sending a fatal error.
async fn accept_startup_packet(
    runtime: &crate::runtime::RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    packet: StartupPacket,
) -> bool {
    runtime.record_pgwire_message("startup");
    let StartupPacket {
        minor,
        parameters,
        protocol_options,
    } = packet;
    let rejection = if let Some(user) = parameters.get("user").filter(|user| !user.is_empty()) {
        state.startup_user = Some(user.clone());
        state.startup_database = parameters.get("database").cloned();
        match replication_mode(&parameters) {
            Err(value) => Some(PgWireError::invalid_replication_value(&value)),
            Ok(_) => validate_startup_parameters(&parameters)
                .err()
                .map(PgWireError::fatal_protocol),
        }
    } else {
        Some(PgWireError::missing_startup_user())
    };
    if let Some(rejection) = rejection {
        runtime.record_pgwire_protocol_error();
        let _ = write_error_response(write_half, &rejection).await;
        return false;
    }
    let negotiated_minor = minor.min(NEWEST_PROTOCOL_MINOR);
    // PostgreSQL answers only a newer minor or unrecognized `_pq_.` options,
    // and reports the full protocol number it will speak.
    if minor > NEWEST_PROTOCOL_MINOR || !protocol_options.is_empty() {
        let negotiated_protocol = (PROTOCOL_MAJOR_3 << 16) | negotiated_minor;
        let _ =
            write_negotiate_protocol_version(write_half, negotiated_protocol, &protocol_options)
                .await;
    }
    state.protocol_minor = negotiated_minor;
    state.startup_parameters = parameters;
    true
}

async fn handle_startup(
    cassie: Arc<Cassie>,
    runtime: &crate::runtime::RuntimeState,
    reader: &mut SocketReader,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    iam_tls: Option<bool>,
) -> ConnectionStep {
    match read_startup_frame(reader).await {
        Ok(StartupFrame::UnsupportedProtocol { major, minor }) => {
            runtime.record_pgwire_protocol_error();
            let _ = write_error_response(
                write_half,
                &PgWireError::unsupported_frontend_protocol(major, minor),
            )
            .await;
            ConnectionStep::Break
        }
        Ok(StartupFrame::Startup(packet)) => {
            if !accept_startup_packet(runtime, write_half, state, packet).await {
                return ConnectionStep::Break;
            }
            let startup_user = state
                .startup_user
                .take()
                .unwrap_or_else(|| "root".to_string());
            let startup_database = state.startup_database.take();
            if cassie.is_workload_pgwire_selector(&startup_user) && iam_tls == Some(false) {
                runtime.record_pgwire_auth_failed();
                let _ = write_error_response(
                    write_half,
                    &PgWireError::auth_failed("authentication failed"),
                )
                .await;
                return ConnectionStep::Break;
            }
            if cassie.authentication_enabled()
                || (cassie.is_workload_pgwire_selector(&startup_user) && iam_tls.is_some())
            {
                let _ = write_auth_cleartext(write_half).await;
                ConnectionStep::Continue(HandshakeState::AwaitPassword {
                    user: startup_user,
                    database: startup_database,
                })
            } else {
                let session = cassie.create_session(&startup_user, startup_database);
                if let Err(error) = apply_startup_parameters(&session, &state.startup_parameters) {
                    let _ = write_error_response(
                        write_half,
                        &PgWireError::from_cassie_error(PgWireSeverity::Fatal, &error),
                    )
                    .await;
                    return ConnectionStep::Break;
                }
                if let Err(error) = cassie.ensure_session_database_exists(&session) {
                    runtime.record_pgwire_protocol_error();
                    let pg_error = PgWireError::from_cassie_error(PgWireSeverity::Fatal, &error);
                    let _ = write_error_response(write_half, &pg_error).await;
                    return ConnectionStep::Break;
                }
                finish_startup(&cassie, runtime, write_half, state, session).await
            }
        }
        Ok(StartupFrame::CancelRequest {
            process_id,
            secret_key,
        }) => {
            runtime.cancel_pgwire_backend(process_id, secret_key);
            ConnectionStep::Break
        }
        Err(HandshakeError::Closed) => ConnectionStep::Break,
        Err(
            HandshakeError::Invalid(_)
            | HandshakeError::InvalidEncoding(_)
            | HandshakeError::Oversize(_)
            | HandshakeError::Fatal(_),
        ) => {
            runtime.record_pgwire_protocol_error();
            let _ = write_error_response(
                write_half,
                &PgWireError::fatal_protocol("invalid startup packet"),
            )
            .await;
            ConnectionStep::Break
        }
    }
}

async fn finish_startup(
    cassie: &Cassie,
    runtime: &crate::runtime::RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    mut session: CassieSession,
) -> ConnectionStep {
    session.observe_pgwire_rollbacks(cassie.runtime());
    state.authenticated = true;
    state.session = Some(session.clone());
    state.ready = ReadyState::Idle;
    runtime.record_pgwire_auth_ok();
    let _ = write_auth_ok(write_half).await;
    // Settings have been applied, and the replication check is the last reader
    // of the startup packet. Release the map's allocation before ReadyForQuery.
    let replication_requested = replication_mode(&std::mem::take(&mut state.startup_parameters))
        == Ok(ReplicationMode::Requested);
    if replication_requested {
        // Cassie has no replication-capable role, so a walsender request is
        // refused after authentication exactly as for a role without the
        // REPLICATION attribute.
        runtime.record_pgwire_protocol_error();
        let _ = write_error_response(write_half, &PgWireError::wal_sender_denied()).await;
        return ConnectionStep::Break;
    }
    let key_length = if state.protocol_minor >= LONG_CANCEL_KEY_MINOR {
        crate::runtime::PGWIRE_SECRET_KEY_LONG_BYTES
    } else {
        crate::runtime::PGWIRE_SECRET_KEY_MIN_BYTES
    };
    let registration = cassie
        .runtime()
        .register_pgwire_backend_with_key_length(key_length);
    session.set_backend_pid(registration.process_id());
    worker_lease::set_backend(session.backend_wait());
    state.activity = Some(cassie.register_activity(&session, state.peer_ip));
    state.parameter_statuses = match write_parameter_statuses(write_half, &session).await {
        Ok(statuses) => statuses,
        Err(_) => return ConnectionStep::Break,
    };
    let _ = write_backend_key_data(
        write_half,
        registration.process_id(),
        registration.secret_key(),
    )
    .await;
    state.backend_registration = Some(registration);
    let _ = write_ready_for_query(write_half, &session).await;
    ConnectionStep::Continue(HandshakeState::Ready)
}

struct PasswordAuthContext<'a> {
    user: String,
    database: Option<String>,
    peer_ip: IpAddr,
    iam: Option<&'a super::iam::Verifier>,
}

async fn authenticate_startup_credential(
    cassie: Arc<Cassie>,
    auth: PasswordAuthContext<'_>,
    credential: String,
    peer_closed: impl std::future::Future<Output = ()>,
) -> Result<Option<CassieSession>, CassieError> {
    let PasswordAuthContext {
        user,
        database,
        peer_ip,
        iam,
    } = auth;
    if let Some(verifier) = iam {
        let attempt = cassie.begin_aws_iam_login(peer_ip)?;
        let identity = verifier
            .verify(&credential)
            .await
            .map_err(|_| CassieError::Unauthorized)?;
        if user
            .trim()
            .eq_ignore_ascii_case(crate::config::AWS_IAM_PGWIRE_SELECTOR)
            && !identity.is_aws
        {
            return Err(CassieError::Unauthorized);
        }
        drop(credential);
        return run_pgwire_blocking(cassie, "pgwire_auth", move |cassie| {
            cassie.complete_aws_iam_login(attempt, &identity.issuer, &identity.role_arn, database)
        })
        .await
        .map(Some);
    }
    worker_lease::with_password_worker(
        cassie.runtime(),
        peer_closed,
        run_pgwire_blocking(Arc::clone(&cassie), "pgwire_auth", move |cassie| {
            cassie
                .authenticate_network_principal(&user, Some(&credential), database, peer_ip)
                .map(|principal| principal.session)
        }),
    )
    .await
}

async fn handle_password(
    cassie: Arc<Cassie>,
    runtime: &crate::runtime::RuntimeState,
    reader: &mut SocketReader,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    auth: PasswordAuthContext<'_>,
    peer_closed: impl std::future::Future<Output = ()>,
) -> ConnectionStep {
    let credential_limit = auth.iam.map(|_| super::iam::MAX_TOKEN_BYTES);
    let requested_user = auth.user.clone();
    let uses_iam = auth.iam.is_some();
    match read_password_message(reader, credential_limit).await {
        Ok(credential) => {
            runtime.record_pgwire_message("password");
            let auth_result =
                authenticate_startup_credential(cassie.clone(), auth, credential, peer_closed)
                    .await;
            match auth_result {
                Ok(None) => ConnectionStep::Break,
                Ok(Some(session)) => {
                    if let Err(error) =
                        apply_startup_parameters(&session, &state.startup_parameters)
                    {
                        let pg_error =
                            PgWireError::from_cassie_error(PgWireSeverity::Fatal, &error);
                        let _ = write_error_response(write_half, &pg_error).await;
                        return ConnectionStep::Break;
                    }
                    finish_startup(&cassie, runtime, write_half, state, session).await
                }
                Err(CassieError::AuthenticationRateLimited) => {
                    runtime.record_pgwire_auth_failed();
                    runtime.record_pgwire_admission("authentication_throttled");
                    let rejection = PgWireError::from_cassie_error(
                        PgWireSeverity::Fatal,
                        &CassieError::AuthenticationRateLimited,
                    );
                    let _ = write_error_response(write_half, &rejection).await;
                    ConnectionStep::Break
                }
                Err(CassieError::Unauthorized) => {
                    runtime.record_pgwire_auth_failed();
                    runtime.record_pgwire_protocol_error();
                    let rejection = if uses_iam {
                        PgWireError::auth_failed("authentication failed")
                    } else {
                        PgWireError::password_auth_failed(&requested_user)
                    };
                    let _ = write_error_response(write_half, &rejection).await;
                    ConnectionStep::Break
                }
                Err(error) => {
                    runtime.record_pgwire_protocol_error();
                    let pg_error = PgWireError::from_cassie_error(PgWireSeverity::Fatal, &error);
                    let _ = write_error_response(write_half, &pg_error).await;
                    ConnectionStep::Break
                }
            }
        }
        Err(HandshakeError::Closed) => ConnectionStep::Break,
        Err(
            HandshakeError::Invalid(error)
            | HandshakeError::InvalidEncoding(error)
            | HandshakeError::Oversize(error)
            | HandshakeError::Fatal(error),
        ) => {
            runtime.record_pgwire_protocol_error();
            let _ = write_error_response(
                write_half,
                &PgWireError::fatal_protocol(format!("invalid password message: {error}")),
            )
            .await;
            ConnectionStep::Break
        }
    }
}

async fn handle_ready(
    cassie: Arc<Cassie>,
    runtime: &crate::runtime::RuntimeState,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    awaiting_sync: &mut bool,
) -> ConnectionStep {
    let read = admission.read(idle_timeout::wait_for_next_message(
        reader,
        write_half,
        state.session.as_ref(),
    ));
    #[cfg(feature = "replay-benchmark-observation")]
    let read = wire_cycle::observe_frontend(&mut state.wire_cycle, read);
    let next = read.await;
    let next_tag = match next {
        Some(idle_timeout::IdleWait::Tag(tag)) => tag,
        Some(idle_timeout::IdleWait::TimedOut(kind)) => {
            let _ = write_error_response(write_half, &idle_timeout::timeout_error(kind)).await;
            return ConnectionStep::Break;
        }
        Some(idle_timeout::IdleWait::Closed) | None => return ConnectionStep::Break,
    };
    if admission.shutdown_requested() {
        admission.mark_refused();
        if next_tag != b'S' {
            return ConnectionStep::Break;
        }
        let Some(session) = state.session.clone() else {
            return ConnectionStep::Break;
        };
        let _ = Box::pin(extended::handle_frontend_message(
            cassie,
            runtime,
            (reader, admission),
            write_half,
            state,
            awaiting_sync,
            &session,
        ))
        .await;
        return ConnectionStep::Break;
    }
    let Some(session) = state.session.clone() else {
        runtime.record_pgwire_protocol_error();
        let _ = write_error_response(
            write_half,
            &PgWireError::auth_required(WireError::NotAuthenticated.to_string()),
        )
        .await;
        return ConnectionStep::Continue(HandshakeState::Ready);
    };
    if *awaiting_sync {
        return handle_sync_wait(
            cassie,
            runtime,
            (reader, admission),
            write_half,
            state,
            awaiting_sync,
            &session,
        )
        .await;
    }
    if next_tag == b'Q' {
        state.pending_trace_parent = None;
        return Box::pin(handle_simple_query(
            cassie,
            runtime,
            (reader, admission),
            write_half,
            state,
        ))
        .await;
    }
    Box::pin(extended::handle_frontend_message(
        cassie,
        runtime,
        (reader, admission),
        write_half,
        state,
        awaiting_sync,
        &session,
    ))
    .await
}

/// Reports an unrecoverable framing error as FATAL 08P01 and ends the connection.
async fn fatal_framing_step(
    runtime: &crate::runtime::RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    message: &str,
) -> ConnectionStep {
    runtime.record_pgwire_protocol_error();
    let _ = write_error_response(write_half, &PgWireError::fatal_protocol(message)).await;
    ConnectionStep::Break
}

async fn handle_sync_wait(
    cassie: Arc<Cassie>,
    runtime: &crate::runtime::RuntimeState,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    awaiting_sync: &mut bool,
    session: &CassieSession,
) -> ConnectionStep {
    let Some(message) = admission
        .read(read_accounted_frontend_message(
            reader,
            &state.portal_memory_controls,
        ))
        .await
    else {
        return ConnectionStep::Break;
    };
    let (message, _body_memory) = match message {
        Ok(message) => message,
        Err(FrontendReadError::Frame(HandshakeError::Closed)) => return ConnectionStep::Break,
        Err(FrontendReadError::Frame(HandshakeError::Fatal(message))) => {
            return fatal_framing_step(runtime, write_half, &message).await;
        }
        Err(
            FrontendReadError::Frame(
                HandshakeError::Invalid(_)
                | HandshakeError::InvalidEncoding(_)
                | HandshakeError::Oversize(_),
            )
            | FrontendReadError::Memory { .. },
        ) => {
            return ConnectionStep::Continue(HandshakeState::Ready);
        }
    };
    if admission.refused() && !matches!(message, state::FrontendMessage::Sync) {
        return ConnectionStep::Break;
    }
    match message {
        state::FrontendMessage::Sync => {
            runtime.record_pgwire_message("sync");
            *awaiting_sync = false;
            state.portal_owners.discard_unstarted_traces();
            state.extended_cycle = transactions::ExtendedCycle::default();
            #[cfg(test)]
            if !state.invalidate_portals_on_sync {
                transactions::observe_portal_cleanup(session);
            }
            if std::mem::take(&mut state.invalidate_portals_on_sync) {
                if let Some(owner) = state.portal_invalidation_owner.take() {
                    if let Some(identity) = owner.identity() {
                        state.clear_portals_owned_by(identity, runtime);
                    }
                }
            }
            let operation = session.with_new_wire_operation();
            transactions::capture_protocol_owner(&operation).await;
            if transactions::finish_query(cassie, runtime, write_half, state, &operation, None)
                .await
                .is_err()
            {
                return ConnectionStep::Break;
            }
        }
        state::FrontendMessage::Terminate => return ConnectionStep::Break,
        state::FrontendMessage::Flush => runtime.record_pgwire_message("flush"),
        _ => {}
    }
    ConnectionStep::Continue(HandshakeState::Ready)
}

async fn write_simple_query_split_error(
    runtime: &crate::runtime::RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    error: simple_query::SplitError,
    failure: Option<&failure_event::FailureEvent>,
) -> ConnectionStep {
    let (sqlstate, message, protocol_error) = match error {
        simple_query::SplitError::Syntax(message) => ("42601", message, true),
        simple_query::SplitError::DuplicateColumn(message) => ("42701", message, false),
        simple_query::SplitError::NumericRange(message) => ("22003", message, true),
        simple_query::SplitError::UndefinedFunction(message) => ("42883", message, true),
        simple_query::SplitError::UndefinedObject(message) => ("42704", message, true),
        simple_query::SplitError::Unsupported(message) => ("0A000", message, true),
        simple_query::SplitError::ResourceLimit(message) => ("54000", message, false),
    };
    if protocol_error {
        runtime.record_pgwire_protocol_error();
    }
    let error = PgWireError::new(PgWireSeverity::Error, sqlstate, message);
    if let Some(failure) = failure {
        failure.emit(session, ("simple_query", "preflight"), &error);
    }
    write_simple_query_error(runtime, write_half, state, session, error).await
}

async fn write_simple_query_error(
    runtime: &crate::runtime::RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    error: PgWireError,
) -> ConnectionStep {
    #[cfg(feature = "replay-benchmark-observation")]
    wire_cycle::abandon(&mut state.wire_cycle, runtime);
    let operation = session.with_new_wire_operation();
    transactions::capture_protocol_owner(&operation).await;
    transactions::fail_owned_query(runtime, state, &operation).await;
    if write_error_response(write_half, &error).await.is_err()
        || writers::write_changed_parameter_statuses(
            write_half,
            session,
            &mut state.parameter_statuses,
        )
        .await
        .is_err()
        || write_ready_for_query(write_half, session).await.is_err()
    {
        ConnectionStep::Break
    } else {
        ConnectionStep::Continue(HandshakeState::Ready)
    }
}

async fn reject_quarantined_simple_query(
    cassie: &Cassie,
    runtime: &crate::runtime::RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &crate::app::CassieSession,
    sql: &str,
) -> Option<ConnectionStep> {
    if let Err(error) = cassie.check_storage_recovery_required() {
        if crate::sql::parser::parse_terminal_transaction_control(sql).is_none() {
            return Some(
                write_simple_query_error(
                    runtime,
                    write_half,
                    state,
                    session,
                    cassie_pg_error(&error),
                )
                .await,
            );
        }
    }
    None
}
