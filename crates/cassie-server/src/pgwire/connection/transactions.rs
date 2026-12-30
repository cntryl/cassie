//! Private operation classification for the selected wire transaction profile.

#[cfg(test)]
#[path = "transactions/portal_snapshot_test_hooks.rs"]
pub(super) mod portal_snapshot_test_hooks;
#[cfg(test)]
#[path = "transactions/sync_memory_tests.rs"]
mod sync_memory_tests;

use super::result_frames::OwnedFrameStorage;
use super::state::SessionState;
#[cfg(test)]
use crate::app::SessionTransactionStatus;
use crate::app::{Cassie, CassieSession, PreflightStatement};
use crate::runtime::{PgwireBackendRegistration, PgwireQueryCancellationGuard, RuntimeState};
use crate::sql::ast::{ParsedStatement, QueryStatement, StatementFamily};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::AsyncWrite;
use tracing::Instrument as _;

/// Runs a short step over the in-memory transaction state. It runs here while
/// no worker holds the transaction, and otherwise waits on a blocking worker,
/// so that the connection task never blocks on another worker's lock.
async fn on_transaction<T: Send + 'static>(
    session: &CassieSession,
    step: impl FnOnce(&CassieSession) -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    if session.transaction_is_uncontended() {
        return Ok(step(session));
    }
    let session = session.clone();
    super::worker_lease::spawn_owned_blocking(move || step(&session)).await
}

/// Protocol-local failures capture contemporaneously.
pub(super) async fn capture_protocol_owner(session: &CassieSession) {
    if !session.may_capture_protocol_owner() {
        return;
    }
    let _ = on_transaction(session, crate::app::FailureAuthority::capture_for_operation).await;
}

#[cfg(test)]
pub(super) fn observe_portal_cleanup(session: &CassieSession) {
    portal_snapshot_test_hooks::after_snapshot(session, session.transaction_status_snapshot());
}

pub(super) async fn capture_and_validate_protocol_owner(
    session: &CassieSession,
) -> Result<(), CassieError> {
    on_transaction(session, |session| {
        let authority = crate::app::FailureAuthority::capture_for_operation(session);
        CassieSession::ensure_admitted_operation_owner(&authority)
    })
    .await
    .map_err(|error| CassieError::Execution(format!("protocol owner worker failed: {error}")))?
}

pub(super) async fn fail_owned_transaction(session: &CassieSession) {
    let session = session.clone();
    let _ = super::worker_lease::spawn_owned_blocking(move || session.fail_operation_transaction())
        .await;
}

pub(super) async fn fail_owned_query(
    runtime: &RuntimeState,
    state: &mut SessionState,
    session: &CassieSession,
) {
    fail_owned_transaction(session).await;
    clear_owned_idle_portals(runtime, state, session);
}

pub(super) fn clear_owned_idle_portals(
    runtime: &RuntimeState,
    state: &mut SessionState,
    session: &CassieSession,
) {
    if let Some(authority) = session.operation_failure_authority() {
        state.adopt_operation_portals(authority);
    }
    session.try_with_retired_operation_owner(|owner| state.clear_portals_owned_by(owner, runtime));
    session.try_with_current_portal_lifetime(|current| state.reconcile_portals(current, runtime));
}

#[cfg(test)]
pub(super) fn clear_idle_portals(
    runtime: &RuntimeState,
    state: &mut SessionState,
    session: &CassieSession,
) {
    if let Some(authority) = session.operation_failure_authority() {
        state.adopt_operation_portals(authority);
    }
    let status = session.transaction_status_snapshot();
    #[cfg(test)]
    portal_snapshot_test_hooks::after_snapshot(session, status);
    if status == SessionTransactionStatus::Idle {
        state.clear_all_portals(runtime);
    }
}

pub(super) struct ActiveQuery {
    pub(super) registration: PgwireQueryCancellationGuard,
    pub(super) controls: QueryExecutionControls,
    /// The statement's encoded tag, which waits for successful publication.
    pub(super) completion: Option<Box<OwnedFrameStorage>>,
}

/// Whether a query's implicit transaction commits on the statement's own
/// worker. Only one that publishes nothing qualifies: its result can still
/// fail to write after the commit without having published anything, and
/// the query saves the separate commit worker that `finish_query` would run.
pub(super) fn commits_on_statement_worker(session: &CassieSession) -> bool {
    !session.operation_was_rejected() && session.implicit_transaction_publishes_nothing()
}

pub(super) async fn commit_implicit_query(
    cassie: Arc<Cassie>,
    session: &CassieSession,
    name: &'static str,
    controls: QueryExecutionControls,
) -> Result<(), CassieError> {
    let transaction_session = session.clone();
    super::run_pgwire_blocking(cassie, name, move |cassie| {
        let committed = cassie.commit_transaction_with_controls(&transaction_session, &controls);
        cassie.end_temporary_transaction(&transaction_session);
        committed
    })
    .await
}

pub(super) async fn commit_implicit_sync(
    cassie: Arc<Cassie>,
    registration: Option<&PgwireBackendRegistration>,
    session: &CassieSession,
) -> Result<(), CassieError> {
    let registration = registration
        .ok_or_else(|| CassieError::Execution("pgwire backend is not registered".to_owned()))?;
    let active = registration.begin_query();
    let cancellation = active.handle();
    let immediate = session.implicit_commit_is_immediate();
    let transaction_session = session.clone();
    let commit = move |cassie: Arc<Cassie>| {
        let started = Instant::now();
        let mut controls = cassie
            .runtime()
            .query_controls_with_cancellation(started, cancellation);
        transaction_session.apply_statement_timeout(&mut controls, started);
        let committed = cassie.commit_transaction_with_controls(&transaction_session, &controls);
        cassie.end_temporary_transaction(&transaction_session);
        committed
    };
    let result = if immediate {
        commit(cassie)
    } else {
        super::run_pgwire_blocking(cassie, "pgwire_implicit_commit", commit).await
    };
    drop(active);
    result
}

/// Ends the statement span an implicit commit ran under.
pub(super) fn finish_commit_trace(
    trace: Option<super::statement_trace::CompletedStatement>,
    error: Option<&CassieError>,
) {
    let Some(trace) = trace else {
        return;
    };
    let status = error.map(|error| super::cassie_pg_error(error).code);
    if let Some(status) = status {
        let span = trace.span();
        span.record("otel.status_code", "ERROR");
        span.record("db.response.status_code", status);
    }
    trace.finish(status);
}

/// Finishes the statement after attempting to write its terminal commit error.
pub(super) async fn write_commit_error(
    write_half: &mut (impl AsyncWrite + Unpin),
    trace: Option<super::statement_trace::CompletedStatement>,
    error: &CassieError,
) -> Result<(), std::io::Error> {
    let response = super::cassie_pg_error(error);
    super::statement_trace::after_terminal_write(
        super::write_error_response(write_half, &response),
        || finish_commit_trace(trace, Some(error)),
    )
    .await
}

/// Sends the tag a commit held back within its statement span, then ends the
/// span, so that the write is a child of the statement as for every other tag.
async fn write_held_tag(
    write_half: &mut (impl AsyncWrite + Unpin),
    trace: Option<super::statement_trace::CompletedStatement>,
    completion: Option<Box<OwnedFrameStorage>>,
) -> Result<(), std::io::Error> {
    let mut written = Ok(());
    if let Some(completion) = completion {
        written = super::response_write::write_terminal(write_half, completion.bytes())
            .instrument(trace.as_ref().map_or_else(
                tracing::Span::current,
                super::statement_trace::CompletedStatement::span,
            ))
            .await;
    }
    if let (Some(trace), Err(_)) = (&trace, &written) {
        trace.span().record("otel.status_code", "ERROR");
    }
    finish_commit_trace(trace, None);
    written
}

pub(super) async fn finish_query(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    active: Option<ActiveQuery>,
) -> Result<(), std::io::Error> {
    let mut trace = state.commit_trace.take_for_commit();
    let mut failed = None;
    let mut completion = None;
    if !session.operation_was_rejected() && session.is_implicit_transaction() {
        if let Some(trace) = &mut trace {
            trace.resume_for_commit();
        }
        let commit = async {
            if let Some(ActiveQuery {
                registration,
                controls,
                completion: pending,
            }) = active
            {
                completion = pending;
                let result =
                    commit_implicit_query(cassie, session, "pgwire_implicit_commit", controls)
                        .await;
                drop(registration);
                result
            } else {
                commit_implicit_sync(cassie, state.backend_registration.as_ref(), session).await
            }
        };
        let result = commit
            .instrument(trace.as_ref().map_or_else(
                tracing::Span::current,
                super::statement_trace::CompletedStatement::span,
            ))
            .await;
        if let Some(trace) = &mut trace {
            trace.commit_finished();
        }
        failed = result.err();
    }
    if let Some(error) = failed {
        #[cfg(feature = "replay-benchmark-observation")]
        super::wire_cycle::abandon(&mut state.wire_cycle, runtime);
        fail_owned_transaction(session).await;
        write_commit_error(write_half, trace, &error).await?;
    } else {
        write_held_tag(write_half, trace, completion).await?;
    }
    clear_owned_idle_portals(runtime, state, session);
    super::writers::write_changed_parameter_statuses(
        write_half,
        session,
        &mut state.parameter_statuses,
    )
    .await?;
    #[cfg(feature = "replay-benchmark-observation")]
    let result = super::wire_cycle::write_ready(write_half, session, state, runtime).await;
    #[cfg(not(feature = "replay-benchmark-observation"))]
    let result = super::write_ready_for_query(write_half, session).await;
    result
}

#[derive(Debug, Default)]
pub(super) enum ExtendedCycle {
    #[default]
    Empty,
    Executing,
    StandaloneComplete,
}

impl ExtendedCycle {
    pub(super) fn start_execute(&mut self) -> Result<bool, CassieError> {
        match self {
            Self::Empty => {
                *self = Self::Executing;
                Ok(true)
            }
            Self::Executing => Ok(false),
            Self::StandaloneComplete => Err(CassieError::Unsupported(
                "standalone DDL requires Sync before another Execute".to_owned(),
            )),
        }
    }
}

/// Whether an idle session begins an implicit transaction for `statement`. Beside
/// other statements of its message, every statement is part of one, and one that
/// cannot run in a transaction is refused there.
pub(super) fn eligible(
    statement: &ParsedStatement,
    catalog: &crate::catalog::Catalog,
    standalone: bool,
) -> bool {
    if !standalone {
        return !matches!(statement.statement, QueryStatement::Transaction(_));
    }
    if statement.statement.family() == StatementFamily::Runtime {
        return !matches!(
            statement.statement,
            QueryStatement::Transaction(_) | QueryStatement::Copy(_)
        );
    }
    crate::app::implicit_ddl_supported(catalog, &statement.statement)
}

/// The statements of a message. One that names what an earlier schema statement of
/// the message may still create keeps its error until its turn comes.
pub(super) type MessageStatements = Vec<Result<PreflightStatement, CassieError>>;

pub(super) fn preflight(
    cassie: &crate::app::Cassie,
    session: &crate::app::CassieSession,
    statements: &[String],
    character_offsets: &[usize],
) -> Result<MessageStatements, CassieError> {
    debug_assert_eq!(statements.len(), character_offsets.len());
    let mut parsed = MessageStatements::with_capacity(statements.len());
    let mut changes_schema = false;
    for (sql, offset) in statements.iter().zip(character_offsets) {
        // Keep the batch path separately owned. A batch may invalidate its
        // earlier cache entries before it reaches its last statement.
        let statement = if statements.len() == 1 {
            cassie.preflight_statement_for_session(session, sql)
        } else {
            cassie
                .parse_statement_for_session(Some(session), sql)
                .map(Into::into)
        };
        let statement = statement.map_err(|mut error| {
            if let CassieError::Diagnostic(diagnostic) = &mut error {
                if let Some(position) = &mut diagnostic.position {
                    *position += offset;
                }
            }
            error
        });
        match statement {
            Err(error) if !changes_schema || !names_missing_object(&error) => return Err(error),
            Ok(statement)
                if statements.len() > 1
                    && matches!(statement.statement, QueryStatement::Copy(_)) =>
            {
                return Err(CassieError::Unsupported(
                    "COPY requires a Query of its own".to_owned(),
                ));
            }
            statement => {
                changes_schema |= statement.as_ref().is_ok_and(|statement| {
                    statement.statement.family() != StatementFamily::Runtime
                });
                parsed.push(statement);
            }
        }
    }
    Ok(parsed)
}

fn names_missing_object(error: &CassieError) -> bool {
    matches!(error.sql_state(), "42704" | "42P01" | "42883" | "3F000")
}
