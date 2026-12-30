//! Simple Query input admission and dispatch.
use std::sync::Arc;
use tracing::Instrument as _;

use super::failure_event::FailureEvent;
use super::trace_parent::leading_remote_parent;
use super::{
    cassie_pg_error, copy, fatal_framing_step, readers::read_simple_query_message,
    reject_quarantined_simple_query, simple_execution, simple_query, transactions,
    write_error_response, write_simple_query_error, write_simple_query_split_error, AsyncWrite,
    Cassie, CassieSession, ConnectionStep, DispatchAdmission, HandshakeError, HandshakeState,
    PgWireError, PgWireSeverity, PgwireReader, SessionState, WireError,
};
use crate::runtime::RuntimeState;
use cassie_runtime::controls::QueryMemoryReservation;

struct AcceptedSimpleQuery {
    statements: Vec<String>,
    character_offsets: Vec<usize>,
    sql: String,
    body_memory: QueryMemoryReservation,
    failure: Option<FailureEvent>,
}

async fn reject_simple_query_read(
    runtime: &crate::runtime::RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    error: HandshakeError,
) -> ConnectionStep {
    let pg_error = match error {
        HandshakeError::Closed => return ConnectionStep::Break,
        HandshakeError::Fatal(message) => {
            return fatal_framing_step(runtime, write_half, &message).await;
        }
        HandshakeError::InvalidEncoding(message) => {
            PgWireError::new(PgWireSeverity::Error, "22021", message)
        }
        HandshakeError::Oversize(message) => {
            PgWireError::new(PgWireSeverity::Error, "54000", message)
        }
        HandshakeError::Invalid(error) => {
            runtime.record_pgwire_protocol_error();
            PgWireError::protocol(format!("invalid simple query message: {error}"))
        }
    };
    write_simple_query_error(runtime, write_half, state, session, pg_error).await
}

pub(super) async fn handle_simple_query(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
) -> ConnectionStep {
    runtime.record_pgwire_message("query");
    runtime.record_pgwire_simple_query();
    let Some(session) = state.session.clone() else {
        runtime.record_pgwire_protocol_error();
        let _ = write_error_response(
            write_half,
            &PgWireError::auth_required(WireError::NotAuthenticated.to_string()),
        )
        .await;
        return ConnectionStep::Continue(HandshakeState::Ready);
    };
    let Some(sql) = admission
        .read(read_simple_query_message(
            reader,
            &state.portal_memory_controls,
        ))
        .await
    else {
        return ConnectionStep::Break;
    };
    let (sql, mut body_memory) = match sql {
        Ok(sql) => sql,
        Err(HandshakeError::Closed) => return ConnectionStep::Break,
        Err(error) => {
            return Box::pin(reject_simple_query_read(
                runtime, write_half, state, &session, error,
            ))
            .await;
        }
    };
    #[cfg(feature = "replay-benchmark-observation")]
    super::wire_cycle::begin(
        &mut state.wire_cycle,
        runtime,
        crate::runtime::PgwireCycleProtocol::Simple,
    );
    if admission.refused() {
        return ConnectionStep::Break;
    }

    if let Some(step) =
        reject_quarantined_simple_query(&cassie, runtime, write_half, state, &session, &sql).await
    {
        return step;
    }
    state.reset_unnamed_query_objects(runtime);
    state.extended_cycle = transactions::ExtendedCycle::default();
    let failure = FailureEvent::start(runtime, || None, || leading_remote_parent(&sql));
    let simple_query::SplitStatements {
        text: statements,
        character_offsets,
    } = match simple_query::split_admitted_query(&sql, &mut body_memory) {
        Ok(statements) => statements,
        Err(error) => {
            return write_simple_query_split_error(
                runtime,
                write_half,
                state,
                &session,
                error,
                failure.as_ref(),
            )
            .await;
        }
    };

    // Boxed: the COPY candidate future holds a `Cassie` and would otherwise
    // inline past the large-future limit into every simple query.
    if let Some(step) = Box::pin(handle_simple_query_copy_candidate(
        cassie.clone(),
        runtime,
        state,
        &session,
        (&statements, &sql),
        (reader, admission),
        write_half,
    ))
    .await
    {
        #[cfg(feature = "replay-benchmark-observation")]
        super::wire_cycle::abandon(&mut state.wire_cycle, runtime);
        return step;
    }

    execute_accepted_simple_query_batch(
        cassie,
        runtime,
        write_half,
        state,
        &session,
        AcceptedSimpleQuery {
            statements,
            character_offsets,
            sql,
            body_memory,
            failure,
        },
    )
    .await
}

async fn handle_simple_query_copy_candidate(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    state: &mut SessionState,
    session: &CassieSession,
    (statements, frontend_sql): (&[String], &str),
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
) -> Option<ConnectionStep> {
    if statements.len() != 1 {
        return None;
    }
    let trace = copy::statement::span(&statements[0], frontend_sql);
    let outcome = copy::handle_simple_copy_candidate(
        cassie,
        runtime,
        state,
        session,
        &statements[0],
        (reader, admission),
        write_half,
    )
    .instrument(trace.clone())
    .await;
    if matches!(outcome, copy::SimpleCopyOutcome::ConnectionClosed) {
        trace.record("otel.status_code", "ERROR");
    }
    if session.is_implicit_transaction() {
        // Refused beside pending extended work, whose commit is not its own.
        crate::trace_context::finish_span(trace);
    } else {
        let handled = matches!(outcome, copy::SimpleCopyOutcome::Handled);
        state
            .commit_trace
            .statement_finished(trace, session, handled);
    }
    match outcome {
        copy::SimpleCopyOutcome::Handled => Some(ConnectionStep::Continue(HandshakeState::Ready)),
        copy::SimpleCopyOutcome::ConnectionClosed => Some(ConnectionStep::Break),
        copy::SimpleCopyOutcome::NotCopy => None,
    }
}

async fn execute_accepted_simple_query_batch(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    query: AcceptedSimpleQuery,
) -> ConnectionStep {
    let AcceptedSimpleQuery {
        statements,
        character_offsets,
        sql,
        body_memory,
        failure,
    } = query;
    let parsed = match transactions::preflight(&cassie, session, &statements, &character_offsets) {
        Ok(parsed) => parsed,
        Err(error) => {
            let error = cassie_pg_error(&error);
            if let Some(failure) = failure {
                failure.emit(session, ("simple_query", "preflight"), &error);
            }
            return write_simple_query_error(runtime, write_half, state, session, error).await;
        }
    };

    let Ok((operation, active)) = simple_execution::run_batch(
        cassie.clone(),
        runtime,
        write_half,
        state,
        session,
        (statements, sql, Some(Arc::new(body_memory))),
        parsed,
    )
    .await
    else {
        return ConnectionStep::Break;
    };

    if transactions::finish_query(cassie, runtime, write_half, state, &operation, active)
        .await
        .is_err()
    {
        return ConnectionStep::Break;
    }
    ConnectionStep::Continue(HandshakeState::Ready)
}
