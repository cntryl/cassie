//! Execute admission before cached, suspended, or fresh portal output.

use super::super::failure_event::FailureEvent;
use super::super::statement_trace;
use super::{
    current_catalog_version, describe_prepared, descriptors, execute_prepared_portal,
    execute_streaming_portal_page, missing_portal_error, prepared_for_portal,
    resume_suspended_portal, run_pgwire_blocking, streamable_portal_query, take_portal_execution,
    transaction_boundary, write_completed_portal, write_empty_query_response, Arc, AsyncWrite,
    Cassie, CassieSession, ExtendedQueryError, PortalExecution, PreparedPortalRequest,
    PreparedStatement, RuntimeState, SessionState, StreamingPortalPageRequest,
    SuspendedPortalRequest,
};

use crate::app::{FailureAuthority, FailureAuthorityIdentity};
use tracing::Instrument as _;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

#[cfg(test)]
#[path = "execute/trace_owner_tests.rs"]
mod trace_owner_tests;

pub(super) async fn handle_execute(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    portal_name: String,
    max_rows: i32,
) -> Result<(), ExtendedQueryError> {
    let trace = statement_trace::execute_statement_span();
    let operation = record_operation(state, &portal_name, &trace);
    let mut slow = crate::trace_context::slow_statement::SlowStatement::start(operation);
    let mut failure = FailureEvent::start(
        runtime,
        || super::frontend::portal_shape(state, &portal_name),
        || None,
    );
    let parent = state.portal_owners.begin_trace_execution(&portal_name);
    if let Some((owner, parent)) = parent.filter(|_| !trace.is_disabled() || failure.is_some()) {
        if trace_owner_matches(session, owner).await {
            let context = parent.context();
            if let Some(failure) = &mut failure {
                failure.attach_trace_parent(&context);
            }
            if !trace.is_disabled() {
                let _ = trace.set_parent(context);
            }
        } else {
            state
                .portal_owners
                .finish_trace_execution(&portal_name, false);
        }
    }
    let result = execute(
        cassie,
        runtime,
        write_half,
        state,
        session,
        &portal_name,
        (
            max_rows,
            statement_trace::ExecuteTrace {
                span: &trace,
                slow: slow.as_mut(),
            },
        ),
    )
    .instrument(trace.clone())
    .await;
    if parent.is_some() {
        state
            .portal_owners
            .finish_trace_execution(&portal_name, result.is_ok());
    }
    if let Err(error) = &result {
        if let Some(failure) = failure {
            failure.emit(session, ("execute", "execute"), error.pg_error.as_ref());
        }
        trace.record("otel.status_code", "ERROR");
        trace.record("db.response.status_code", error.pg_error.code);
        if let Some(slow) = &mut slow {
            slow.set_status(error.pg_error.code);
        }
    }
    if result.is_ok() {
        state
            .commit_trace
            .statement_finished_observed(trace, slow, session, true);
    } else {
        state.commit_trace.defer_execute_failure(trace, slow);
    }
    result
}

/// Names the portal's operation on its span, and links an explicit `COMMIT` to
/// the statements it publishes.
fn record_operation(
    state: &mut SessionState,
    portal_name: &str,
    trace: &tracing::Span,
) -> &'static str {
    if trace.is_disabled() && !crate::trace_context::slow_statement::SlowStatement::enabled() {
        return "EXECUTE";
    }
    let Some(parsed) = state
        .portals
        .get(portal_name)
        .and_then(|portal| state.statement_for_portal(portal))
        .and_then(|prepared| prepared.parsed.clone())
    else {
        return "EXECUTE";
    };
    let operation = statement_trace::operation_name(&parsed.statement);
    trace.record("db.operation.name", operation);
    statement_trace::record_summary(trace, &parsed.statement);
    state.commit_trace.link_commit(trace, &parsed.statement);
    operation
}

async fn trace_owner_matches(session: &CassieSession, expected: FailureAuthorityIdentity) -> bool {
    let mut observed = None;
    session.try_with_current_portal_lifetime(|current| observed = Some(current == expected));
    if let Some(matches) = observed {
        return matches;
    }
    // Wait off the connection task when the owner is contended. Read a separate
    // snapshot so Execute's normal operation capture and admission stay intact.
    let session = session.clone();
    super::super::worker_lease::spawn_owned_blocking(move || {
        FailureAuthority::capture(&session).identity() == Some(expected)
    })
    .await
    .unwrap_or(false)
}

async fn execute(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    portal_name: &str,
    (max_rows, trace): (i32, statement_trace::ExecuteTrace<'_>),
) -> Result<(), ExtendedQueryError> {
    runtime.record_pgwire_extended_query();
    if let Some(owner) = state.portal_owner_identity(portal_name) {
        session.expect_portal_owner(owner);
    }
    let quarantined = admit_recovery_execute(&cassie, state, portal_name)?;
    let (max_rows, first_execute) =
        transaction_boundary::prepare_execute(state, session, portal_name, max_rows)?;
    let (portal, suspended) = take_portal_execution(state, portal_name)
        .ok_or_else(|| missing_portal_error(portal_name))?;

    show_resumed_statement(state, session, &portal);
    if let Some(owner) = state.sorted_portal.take(portal_name) {
        return resume_admitted_sorted_portal(
            cassie,
            runtime,
            write_half,
            super::sorted_portal::Request {
                state,
                session,
                portal: &portal,
                max_rows,
            },
            owner,
        )
        .await;
    }

    if let Some(suspended) = suspended.filter(|_| !quarantined) {
        return resume_admitted_portal(
            cassie,
            runtime,
            write_half,
            SuspendedPortalRequest {
                state,
                session,
                portal_name,
                portal: &portal,
                suspended,
                max_rows,
            },
        )
        .await;
    }
    if let Some(command) = portal.completed_command.as_deref().filter(|_| !quarantined) {
        return rerun_completed_portal(write_half, state, session, portal_name, command).await;
    }

    execute_fresh_portal(
        cassie,
        runtime,
        write_half,
        (state, session, trace),
        portal_name,
        &portal,
        (max_rows, first_execute),
    )
    .await
}

/// Shows the statement of a portal that a further Execute continues. A portal
/// that starts now replaces this.
fn show_resumed_statement(state: &SessionState, session: &CassieSession, portal: &PortalExecution) {
    if let Ok(prepared) = prepared_for_portal(state, portal) {
        if let Some(parsed) = prepared.parsed.as_deref() {
            session.statement_resumed(&parsed.statement, &prepared.query);
        }
    }
}

async fn execute_fresh_portal(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    (state, session, trace): (
        &mut SessionState,
        &CassieSession,
        statement_trace::ExecuteTrace<'_>,
    ),
    portal_name: &str,
    portal: &PortalExecution,
    (max_rows, first_execute): (usize, bool),
) -> Result<(), ExtendedQueryError> {
    let prepared = prepared_for_portal(state, portal)?;
    refresh_prepared_descriptor(&cassie, session, state, &prepared).await?;
    let Some(parsed) = prepared.parsed.as_deref().cloned() else {
        super::super::transactions::capture_and_validate_protocol_owner(session)
            .await
            .map_err(|error| ExtendedQueryError::cassie(&error))?;
        return write_empty_query_response(write_half)
            .await
            .map_err(|error| ExtendedQueryError::write_failed(&error));
    };
    session.statement_started(&parsed.statement, &prepared.query);
    let standalone = transaction_boundary::admit_statement(
        Arc::clone(&cassie),
        state,
        session,
        &parsed,
        &cassie.catalog,
        first_execute,
    )
    .await?;
    if let Some(authority) = session.operation_failure_authority() {
        state.adopt_operation_portals(authority);
    }
    if streamable_portal_query(&prepared, max_rows) && state.portal_reads.get(portal_name).is_none()
    {
        super::super::transactions::capture_and_validate_protocol_owner(session)
            .await
            .map_err(|error| ExtendedQueryError::cassie(&error))?;
        return execute_streaming_portal_page(
            cassie,
            write_half,
            StreamingPortalPageRequest {
                state,
                session,
                portal_name,
                portal,
                prepared: &prepared,
                max_rows,
                rows_emitted: 0,
                cancellation: None,
            },
        )
        .await;
    }
    let result = execute_prepared_portal(
        cassie,
        runtime,
        write_half,
        state,
        session,
        PreparedPortalRequest {
            portal_name,
            portal,
            prepared: &prepared,
            parsed,
            max_rows,
            standalone,
        },
        Some(trace),
    )
    .await;
    super::super::transactions::clear_owned_idle_portals(runtime, state, session);
    result
}

/// Re-executing a completed portal: row-returning portals report a zero count,
/// and PostgreSQL refuses to run the others again.
async fn rerun_completed_portal(
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &SessionState,
    session: &CassieSession,
    portal_name: &str,
    command: &str,
) -> Result<(), ExtendedQueryError> {
    super::super::transactions::capture_and_validate_protocol_owner(session)
        .await
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    if command == super::portal_state::NOT_RERUNNABLE {
        return Err(ExtendedQueryError::sqlstate(
            "55000",
            format!("portal \"{portal_name}\" cannot be run"),
        ));
    }
    write_completed_portal(write_half, command, &state.portal_memory_controls).await
}

async fn resume_admitted_sorted_portal(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    request: super::sorted_portal::Request<'_>,
    owner: super::super::sorted_portal::Owner,
) -> Result<(), ExtendedQueryError> {
    super::super::transactions::capture_and_validate_protocol_owner(request.session)
        .await
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    if let Err(error) = authenticate_suspended_portal(&cassie, request.session).await {
        if request.state.remove_portal(&request.portal.name).is_some() {
            runtime.record_pgwire_portal_delta(-1);
        }
        return Err(error);
    }
    super::sorted_portal::resume(cassie, write_half, request, owner).await
}

async fn resume_admitted_portal(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    request: SuspendedPortalRequest<'_>,
) -> Result<(), ExtendedQueryError> {
    super::super::transactions::capture_and_validate_protocol_owner(request.session)
        .await
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    if let Err(error) = authenticate_suspended_portal(&cassie, request.session).await {
        if let Some(cancellation) = request.suspended.cancellation.as_ref() {
            request.state.clear_query_cancellation(cancellation);
        }
        if request.state.remove_portal(request.portal_name).is_some() {
            runtime.record_pgwire_portal_delta(-1);
        }
        return Err(error);
    }
    resume_suspended_portal(cassie, write_half, request).await
}

async fn authenticate_suspended_portal(
    cassie: &Arc<Cassie>,
    session: &CassieSession,
) -> Result<(), ExtendedQueryError> {
    if !session.uses_aws_iam() {
        return Ok(());
    }
    let authenticated = session.clone();
    run_pgwire_blocking(Arc::clone(cassie), "pgwire_auth", move |cassie| {
        cassie.ensure_session_database_access(&authenticated)
    })
    .await
    .map_err(|error| ExtendedQueryError::cassie(&error))
}

async fn refresh_prepared_descriptor(
    cassie: &Arc<Cassie>,
    session: &CassieSession,
    state: &SessionState,
    prepared: &PreparedStatement,
) -> Result<(), ExtendedQueryError> {
    if descriptors::reusable(cassie, session, state, prepared).is_some() {
        return Ok(());
    }
    if let Some(descriptor) = state.prepared_result_descriptors.get(&prepared.id).cloned() {
        let shape = descriptors::shape_context(cassie, session, prepared);
        let catalog_version = current_catalog_version(cassie, session);
        if session.transaction_catalog_overlay().is_some()
            || descriptor.catalog_version() != catalog_version
        {
            super::super::transactions::capture_and_validate_protocol_owner(session)
                .await
                .map_err(|error| ExtendedQueryError::cassie(&error))?;
            let columns =
                describe_prepared(Arc::clone(cassie), session.clone(), prepared.clone()).await?;
            descriptors::validate_prepared_result_types(Some(&descriptor), &columns)?;
            descriptor.confirm(catalog_version, shape);
        }
    }
    Ok(())
}

fn admit_recovery_execute(
    cassie: &Cassie,
    state: &SessionState,
    portal_name: &str,
) -> Result<bool, ExtendedQueryError> {
    let quarantined = cassie.check_storage_recovery_required().is_err();
    if quarantined {
        let parsed = state
            .portals
            .get(portal_name)
            .and_then(|portal| state.statement_for_portal(portal))
            .and_then(|prepared| prepared.parsed.as_ref())
            .ok_or_else(|| {
                ExtendedQueryError::cassie(
                    &cassie
                        .check_storage_recovery_required()
                        .expect_err("latched recovery requirement"),
                )
            })?;
        cassie
            .check_storage_statement_admission(&parsed.statement)
            .map_err(|error| ExtendedQueryError::cassie(&error))?;
    }
    Ok(quarantined)
}
