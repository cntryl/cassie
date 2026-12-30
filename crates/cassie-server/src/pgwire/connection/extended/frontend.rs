//! One extended-protocol message retains its operation through async output.
use super::super::failure_event::FailureEvent;
use super::super::failure_fingerprint::statement_shape;
use super::super::frontend_input::DispatchAdmission;
use super::super::state::DescribeTarget;
use super::super::trace_parent::{prepared_marker, PREPARED_MARKER_NAME};
use super::super::{read_accounted_frontend_message, readers::FrontendReadError};
use super::{
    dispatch_message, write_error_response, Arc, AsyncWrite, Cassie, CassieSession, ConnectionStep,
    FrontendMessage, HandshakeError, HandshakeState, PgWireError, PgWireSeverity, PgwireReader,
    RuntimeState, SessionState,
};
use cassie_runtime::controls::QueryMemoryReservation;

pub(super) enum DispatchOutcome {
    Continue,
    Break,
}

async fn fail_frontend_message(
    write_half: &mut (impl AsyncWrite + Unpin),
    runtime: &RuntimeState,
    state: &mut SessionState,
    awaiting_sync: &mut bool,
    session: &CassieSession,
    error: &PgWireError,
) -> ConnectionStep {
    #[cfg(feature = "replay-benchmark-observation")]
    super::super::wire_cycle::abandon(&mut state.wire_cycle, runtime);
    let operation = session.with_new_wire_operation();
    super::super::transactions::capture_protocol_owner(&operation).await;
    super::super::transactions::fail_owned_query(runtime, state, &operation).await;
    let _ = write_error_response(write_half, error).await;
    *awaiting_sync = true;
    ConnectionStep::Continue(HandshakeState::Ready)
}

async fn reject_frontend_read(
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    awaiting_sync: &mut bool,
    session: &CassieSession,
    error: FrontendReadError,
) -> ConnectionStep {
    let pg_error = match error {
        FrontendReadError::Memory { tag, message } => {
            let code = if tag == b'P' { "53200" } else { "54000" };
            PgWireError::new(PgWireSeverity::Error, code, message)
        }
        FrontendReadError::Frame(error) => match error {
            HandshakeError::Closed => return ConnectionStep::Break,
            HandshakeError::Fatal(message) => {
                return super::super::fatal_framing_step(runtime, write_half, &message).await;
            }
            HandshakeError::Oversize(message) => {
                PgWireError::new(PgWireSeverity::Error, "54000", message)
            }
            HandshakeError::InvalidEncoding(message) => {
                PgWireError::new(PgWireSeverity::Error, "22021", message)
            }
            HandshakeError::Invalid(error) => {
                runtime.record_pgwire_protocol_error();
                PgWireError::protocol(format!("invalid frontend message: {error}"))
            }
        },
    };
    fail_frontend_message(
        write_half,
        runtime,
        state,
        awaiting_sync,
        session,
        &pg_error,
    )
    .await
}

async fn handle_trace_marker(
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    awaiting_sync: &mut bool,
    session: &CassieSession,
    query: &str,
    parameter_type_oids: &[i32],
) -> ConnectionStep {
    runtime.record_pgwire_message("parse");
    let Ok(parent) = prepared_marker(query, parameter_type_oids) else {
        runtime.record_pgwire_protocol_error();
        return fail_frontend_message(
            write_half,
            runtime,
            state,
            awaiting_sync,
            session,
            &PgWireError::protocol("invalid traceparent control Parse"),
        )
        .await;
    };
    if super::write_parse_complete(write_half).await.is_err() {
        return ConnectionStep::Break;
    }
    state.pending_trace_parent = parent;
    ConnectionStep::Continue(HandshakeState::Ready)
}

fn statement_boundary(message: &FrontendMessage) -> Option<(&'static str, &'static str)> {
    match message {
        FrontendMessage::Parse { .. } => Some(("parse", "prepare")),
        FrontendMessage::Bind { .. } => Some(("bind", "bind")),
        FrontendMessage::Describe { .. } => Some(("describe", "describe")),
        _ => None,
    }
}

fn prepared_shape(state: &SessionState, message: &FrontendMessage) -> Option<u64> {
    let name = match message {
        FrontendMessage::Bind { statement, .. } => statement,
        FrontendMessage::Describe {
            target: DescribeTarget::Statement,
            name,
        } => name,
        FrontendMessage::Describe {
            target: DescribeTarget::Portal,
            name,
        } => return portal_shape(state, name),
        _ => return None,
    };
    statement_shape(state.prepared_statements.get(name)?.parsed.as_deref()?)
}

pub(super) fn portal_shape(state: &SessionState, name: &str) -> Option<u64> {
    let portal = state.portals.get(name)?;
    let prepared = state
        .portal_statements
        .get(name)
        .filter(|prepared| prepared.id == portal.prepared_id)
        .or_else(|| {
            state
                .prepared_statements
                .get(&portal.statement_name)
                .filter(|prepared| prepared.id == portal.prepared_id)
        })?;
    statement_shape(prepared.parsed.as_deref()?)
}

async fn read_started_frontend(
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    state: &mut SessionState,
    runtime: &RuntimeState,
) -> Option<Result<(FrontendMessage, Option<QueryMemoryReservation>), FrontendReadError>> {
    #[cfg(not(feature = "replay-benchmark-observation"))]
    let _ = runtime;
    let read = admission.read_started(read_accounted_frontend_message(
        reader,
        &state.portal_memory_controls,
    ));
    #[cfg(feature = "replay-benchmark-observation")]
    let read = super::super::wire_cycle::observe_frontend(&mut state.wire_cycle, read);
    let message = read.await;
    #[cfg(feature = "replay-benchmark-observation")]
    if matches!(&message, Some(Ok((FrontendMessage::Bind { .. }, _)))) {
        super::super::wire_cycle::begin(
            &mut state.wire_cycle,
            runtime,
            crate::runtime::PgwireCycleProtocol::Prepared,
        );
    }
    message
}

pub(in crate::pgwire::connection) async fn handle_frontend_message(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    awaiting_sync: &mut bool,
    session: &CassieSession,
) -> ConnectionStep {
    let trace_parent = state.pending_trace_parent.take();
    let Some(message) = read_started_frontend((reader, admission), state, runtime).await else {
        return ConnectionStep::Break;
    };
    let (message, body_memory) = match message {
        Ok(message) => message,
        Err(FrontendReadError::Frame(HandshakeError::Closed)) => return ConnectionStep::Break,
        Err(_) if admission.refused() => return ConnectionStep::Break,
        Err(error) => {
            return reject_frontend_read(runtime, write_half, state, awaiting_sync, session, error)
                .await;
        }
    };
    if admission.refused() && !matches!(message, FrontendMessage::Sync) {
        return ConnectionStep::Break;
    }

    if let FrontendMessage::Parse {
        name,
        query,
        parameter_type_oids,
    } = &message
    {
        if name == PREPARED_MARKER_NAME {
            return handle_trace_marker(
                runtime,
                write_half,
                state,
                awaiting_sync,
                session,
                query,
                parameter_type_oids,
            )
            .await;
        }
    }

    let operation_session = session.with_new_wire_operation();
    let session = &operation_session;
    if !matches!(&message, FrontendMessage::Execute { .. }) {
        super::super::transactions::capture_protocol_owner(session).await;
    }
    let invalidate_portals_on_error = matches!(
        &message,
        FrontendMessage::Parse { query, .. }
            if query
                .trim_start()
                .get(..5)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("copy "))
    );
    let failure = statement_boundary(&message).and_then(|boundary| {
        FailureEvent::start(
            runtime,
            || prepared_shape(state, &message),
            || trace_parent.map(super::super::trace_parent::RemoteParent::context),
        )
        .map(|failure| (failure, boundary))
    });
    let dispatched = dispatch_message(
        Arc::clone(&cassie),
        runtime,
        write_half,
        state,
        session,
        (message, trace_parent, body_memory),
    )
    .await;
    #[cfg(test)]
    super::super::wire_failure_test_hooks::after_worker(&cassie, session);
    match dispatched {
        Ok(DispatchOutcome::Continue) => ConnectionStep::Continue(HandshakeState::Ready),
        Ok(DispatchOutcome::Break) => ConnectionStep::Break,
        Err(error) => {
            #[cfg(feature = "replay-benchmark-observation")]
            super::super::wire_cycle::abandon(&mut state.wire_cycle, runtime);
            if let Some((failure, boundary)) = failure {
                failure.emit(session, boundary, error.pg_error.as_ref());
            }
            if error.record_protocol_error {
                runtime.record_pgwire_protocol_error();
            }
            super::super::transactions::capture_protocol_owner(session).await;
            #[cfg(test)]
            if cassie.check_storage_recovery_required().is_err() {
                super::super::transactions::observe_portal_cleanup(session);
            }
            super::super::transactions::fail_owned_query(runtime, state, session).await;
            write_dispatch_error(write_half, state, session, error.pg_error.as_ref()).await;
            state.invalidate_portals_on_sync |= invalidate_portals_on_error;
            if invalidate_portals_on_error {
                state.portal_invalidation_owner = session.operation_failure_authority().cloned();
            }
            *awaiting_sync = true;
            ConnectionStep::Continue(HandshakeState::Ready)
        }
    }
}

async fn write_dispatch_error(
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    error: &PgWireError,
) {
    let _ = super::super::statement_trace::after_terminal_write(
        write_error_response(write_half, error),
        || state.commit_trace.finish_execute_failure(session),
    )
    .await;
}
