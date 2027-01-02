//! Ordered statement execution within an accepted Simple Query boundary.

#[cfg(test)]
#[path = "simple_admission_tests.rs"]
mod admission_tests;

#[cfg(test)]
#[path = "simple_execution_tests.rs"]
mod result_error_tests;

use super::extended::sorted_portal;
use super::failure_event::FailureEvent;
use super::failure_fingerprint::statement_shape;
use super::result_frames::OwnedFrameStorage;
use super::state::SessionState;
use super::statement_trace;
use super::trace_parent;
use super::writers::{
    self, is_shown_to, write_simple_query_result, write_simple_query_rows, write_wire_notice,
    WireNotice,
};
use super::{
    cassie_pg_error, run_pgwire_blocking, transactions, write_empty_query_response,
    write_error_response, AsyncWrite, AsyncWriteExt, Cassie, CassieSession, PgWireError,
};
use crate::runtime::RuntimeState;
use crate::sql::ast::{AlterTableOperation, ParsedStatement, QueryStatement, TransactionAction};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::Instrument as _;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

#[cfg(test)]
#[path = "simple_execution/implicit_commit_tests.rs"]
mod implicit_commit_tests;

pub(super) async fn run_batch(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    query: (Vec<String>, String, Option<Arc<QueryMemoryReservation>>),
    parsed: transactions::MessageStatements,
) -> Result<(CassieSession, Option<transactions::ActiveQuery>), ()> {
    let (statements, frontend_sql, input_memory) = query;
    if matches!(parsed.as_slice(), [Ok(table), Ok(index)] if crate::app::is_indexed_table_batch(table, index))
        && !session.is_transaction_active()
        && !session.is_transaction_failed()
    {
        let statements = statements.try_into().map_err(|_| ())?;
        return run_indexed_table_batch(
            cassie,
            runtime,
            write_half,
            state,
            session,
            (statements, frontend_sql, input_memory),
        )
        .await
        .map(|operation| (operation, None));
    }
    let frontend_sql = Arc::new(frontend_sql);
    let mut operation = session.with_new_wire_operation();
    if statements.is_empty() {
        transactions::capture_protocol_owner(&operation).await;
        write_empty_query_response(write_half)
            .await
            .map_err(|_| ())?;
    }
    let statement_count = statements.len();
    let standalone = statement_count == 1;
    let mut active = None;
    let mut implicit_owner = None;
    for (index, (statement, parsed)) in statements.into_iter().zip(parsed).enumerate() {
        // The new operation has not joined the transaction yet, so the session
        // itself finds what the earlier statements created.
        let parsed = parsed.or_else(|error| {
            cassie
                .parse_statement_for_session(Some(session), &statement)
                .map(Into::into)
                .map_err(|_| error)
        });
        operation = session.with_new_wire_operation();
        let session = &operation;
        let Some(parsed) = report_parse_error(runtime, write_half, state, session, parsed).await?
        else {
            break;
        };
        let notice = statement_notice(&cassie, session, &parsed, standalone);
        if let Err(error) = begin_implicit(&cassie, session, &parsed, standalone) {
            let _ = write_error_response(write_half, &cassie_pg_error(&error)).await;
            break;
        }
        let (trace, mut slow) = statement_trace::observe_simple_statement(&parsed.statement);
        if standalone && !trace.is_disabled() {
            if let Some(parent) = trace_parent::leading_remote_parent(&frontend_sql) {
                let _ = trace.set_parent(parent);
            }
        }
        state.commit_trace.link_commit(&trace, &parsed.statement);
        let result = execute_simple_statement(
            cassie.clone(),
            runtime,
            write_half,
            state,
            session,
            SimpleStatement {
                sql: statement,
                frontend_sql: Arc::clone(&frontend_sql),
                input_memory: input_memory.clone(),
                parsed: &parsed,
                notice,
                trace: &trace,
                observe_slow: slow.is_some(),
                slow: slow.as_mut(),
                finishes_query: index + 1 == statement_count,
            },
        )
        .instrument(trace.clone())
        .await;
        let succeeded = matches!(&result, Ok(StatementOutcome::Succeeded(_)));
        if !succeeded {
            trace.record("otel.status_code", "ERROR");
        }
        state
            .commit_trace
            .statement_finished_observed(trace, slow, session, succeeded);
        match result? {
            StatementOutcome::Succeeded(completion) => {
                active = completion.map(|completion| *completion);
                implicit_owner = (index + 1 < statement_count && session.is_implicit_transaction())
                    .then(|| session.clone());
            }
            StatementOutcome::Failed => {
                // Rejected admission has no owner. The previous statement in
                // this message can still retire its own implicit transaction.
                let owner = implicit_owner
                    .as_ref()
                    .filter(|_| session.operation_was_rejected())
                    .unwrap_or(session);
                transactions::fail_owned_query(runtime, state, owner).await;
                break;
            }
        }
    }
    Ok((operation, active))
}

/// The parsed statement, or `None` after its error was sent.
async fn report_parse_error(
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    parsed: Result<crate::app::PreflightStatement, CassieError>,
) -> Result<Option<crate::app::PreflightStatement>, ()> {
    match parsed {
        Ok(parsed) => Ok(Some(parsed)),
        Err(error) => {
            transactions::capture_protocol_owner(session).await;
            runtime.record_pgwire_protocol_error();
            write_error_response(write_half, &cassie_pg_error(&error))
                .await
                .map_err(|_| ())?;
            transactions::fail_owned_query(runtime, state, session).await;
            Ok(None)
        }
    }
}

/// Begins the implicit transaction of `parsed` in an idle session. The statements
/// of one message share it.
fn begin_implicit(
    cassie: &Cassie,
    session: &CassieSession,
    parsed: &ParsedStatement,
    standalone: bool,
) -> Result<(), CassieError> {
    if session.is_transaction_active()
        || session.is_transaction_failed()
        || !transactions::eligible(parsed, &cassie.catalog, standalone)
    {
        return Ok(());
    }
    session.begin_implicit_transaction_for_operation(session.operation_failure_authority())?;
    if !standalone {
        session.begin_implicit_block();
    }
    Ok(())
}

struct SimpleStatement<'a> {
    sql: String,
    frontend_sql: Arc<String>,
    input_memory: Option<Arc<QueryMemoryReservation>>,
    parsed: &'a ParsedStatement,
    notice: Option<WireNotice>,
    trace: &'a tracing::Span,
    observe_slow: bool,
    slow: Option<&'a mut crate::trace_context::slow_statement::SlowStatement>,
    finishes_query: bool,
}

enum StatementOutcome {
    Succeeded(Option<Box<transactions::ActiveQuery>>),
    Failed,
}

async fn execute_simple_statement(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    mut statement: SimpleStatement<'_>,
) -> Result<StatementOutcome, ()> {
    let parsed = statement.parsed;
    let trace = statement.trace;
    let finishes_query = statement.finishes_query;
    let registration = state.backend_registration.as_ref().ok_or(())?;
    let cancellation = registration.begin_query();
    let cancellation_handle = cancellation.handle();
    session.statement_started(&parsed.statement, &statement.sql);
    let failure = FailureEvent::start(
        runtime,
        || statement_shape(parsed),
        || trace_parent::leading_remote_parent(&statement.frontend_sql),
    );
    let admission = super::blocking::prepare_pgwire_worker(
        &cassie,
        session,
        &parsed.statement,
        &cancellation_handle,
    )
    .await;
    let notice = statement.notice.take();
    let mut slow = statement.slow.take();
    let (phase, query_result) = match admission {
        Ok(admission) => (
            "execute",
            run_simple_worker(
                &cassie,
                state,
                session,
                statement,
                (&cancellation_handle, admission),
            )
            .await,
        ),
        Err(error) => ("admission", Err(error)),
    };
    #[cfg(feature = "replay-benchmark-observation")]
    if query_result.is_ok() {
        super::wire_cycle::worker_returned(&mut state.wire_cycle);
    }
    #[cfg(test)]
    super::wire_failure_test_hooks::after_worker(&cassie, session);
    let registration =
        if finishes_query && query_result.is_ok() && session.is_implicit_transaction() {
            Some(cancellation)
        } else {
            drop(cancellation);
            None
        };
    transactions::clear_owned_idle_portals(runtime, state, session);

    if query_result.is_err() {
        runtime.record_pgwire_protocol_error();
    }
    let completion = complete_simple_statement(
        &cassie,
        write_half,
        session,
        (query_result, notice),
        (&cancellation_handle, trace, &failure, phase),
        (
            registration,
            matches!(&parsed.statement, QueryStatement::Select(_)),
        ),
        slow.as_deref_mut(),
    )
    .await;
    #[cfg(feature = "replay-benchmark-observation")]
    if matches!(&completion, Ok((StatementOutcome::Succeeded(_), _))) {
        super::wire_cycle::delivery_returned(&mut state.wire_cycle);
    }
    if let (Some(slow), Ok((_, Some(status)))) = (slow, &completion) {
        slow.set_status(status);
    }
    completion.map(|(result, _)| result)
}

type SimpleResult = Result<(sorted_portal::Output, SimpleCompletion), CassieError>;

async fn complete_simple_statement(
    cassie: &Arc<Cassie>,
    write_half: &mut (impl AsyncWrite + Unpin),
    session: &CassieSession,
    (query_result, notice): (SimpleResult, Option<WireNotice>),
    (cancellation_handle, trace, failure, phase): (
        &cassie_runtime::controls::QueryCancellationHandle,
        &tracing::Span,
        &Option<FailureEvent>,
        &'static str,
    ),
    (registration, select): (Option<crate::runtime::PgwireQueryCancellationGuard>, bool),
    slow: Option<&mut crate::trace_context::slow_statement::SlowStatement>,
) -> Result<(StatementOutcome, Option<&'static str>), ()> {
    match query_result {
        Ok((result, (controls, committed, worker, commit))) => {
            if let Some(notice) = notice {
                write_wire_notice(write_half, &notice)
                    .await
                    .map_err(|_| ())?;
            }
            let observed_rows = match (&slow, select, &result) {
                (Some(_), true, sorted_portal::Output::Fitted(result)) => Some(result.row_count()),
                _ => None,
            };
            let holds_tag = registration.is_some() || matches!(committed, Some(Err(_)));
            let completion = write_statement_result(
                cassie,
                write_half,
                session,
                result,
                holds_tag,
                (cancellation_handle, &controls, select.then_some(trace)),
            )
            .await;
            match completion {
                Ok(completion) => {
                    if let Some(slow) = slow {
                        if let Some(worker) = worker {
                            slow.record_worker(worker, commit);
                        }
                        if let Some(rows) = observed_rows {
                            slow.record_scan(&controls, rows);
                        }
                    }
                    let status = committed
                        .as_ref()
                        .and_then(|outcome| outcome.as_ref().err())
                        .map(|error| cassie_pg_error(error).code);
                    report_worker_commit(write_half, session, committed).await?;
                    Ok((
                        StatementOutcome::Succeeded(registration.map(|registration| {
                            Box::new(transactions::ActiveQuery {
                                registration,
                                controls,
                                completion: completion.map(Box::new),
                            })
                        })),
                        status,
                    ))
                }
                Err(error) => {
                    let error = error.ok_or(())?;
                    transactions::fail_owned_transaction(session).await;
                    write_statement_error(write_half, trace, (failure, session, "result"), &error)
                        .await
                        .map(|outcome| (outcome, Some(error.code)))
                }
            }
        }
        Err(error) => {
            let error = cassie_pg_error(&error);
            write_statement_error(write_half, trace, (failure, session, phase), &error)
                .await
                .map(|outcome| (outcome, Some(error.code)))
        }
    }
}

async fn run_simple_worker(
    cassie: &Arc<Cassie>,
    state: &SessionState,
    session: &CassieSession,
    statement: SimpleStatement<'_>,
    (cancellation, admission): (
        &cassie_runtime::controls::QueryCancellationHandle,
        Option<crate::runtime::PgwireQueryAdmission>,
    ),
) -> Result<(sorted_portal::Output, SimpleCompletion), CassieError> {
    statement_trace::observe_scan(
        statement.trace,
        &statement.parsed.statement,
        admission.as_ref(),
        statement.observe_slow,
    );
    let SimpleStatement {
        sql,
        frontend_sql,
        input_memory,
        parsed,
        finishes_query,
        observe_slow,
        ..
    } = statement;
    let execution_session = session.clone();
    session.note_operation_worker_started();
    let offer = sorted_portal::offer_for_query(cassie, state, parsed, false, false);
    let worker_cancel = cancellation.clone();
    sorted_portal::run_prepared(
        cassie,
        "pgwire_simple_query",
        offer,
        cancellation,
        move |cassie, offer| {
            let _input_memory = input_memory;
            execute_on_worker(
                &cassie,
                &execution_session,
                (&sql, &frontend_sql),
                (&worker_cancel, admission),
                (finishes_query, observe_slow, offer),
            )
        },
    )
    .await
}

/// A statement's result and controls, plus the outcome of its implicit
/// COMMIT when that ran on the same worker.
type SimpleCompletion = (
    cassie_runtime::controls::QueryExecutionControls,
    Option<Result<(), CassieError>>,
    Option<Duration>,
    Option<Duration>,
);
type WorkerOutcome = (
    crate::app::transport::portal::sorted::PreparedPortalOutput,
    SimpleCompletion,
);

/// Executes one admitted statement. When it finishes the query and its
/// implicit transaction publishes nothing, it also commits here, so the
/// query needs no separate commit worker.
fn execute_on_worker(
    cassie: &Cassie,
    session: &CassieSession,
    query: (&str, &str),
    admission: (
        &cassie_runtime::controls::QueryCancellationHandle,
        Option<crate::runtime::PgwireQueryAdmission>,
    ),
    (finishes_query, observe_slow, offer): (
        bool,
        bool,
        Option<crate::app::transport::portal::sorted::SortSpillOffer>,
    ),
) -> Result<WorkerOutcome, CassieError> {
    use crate::app::transport::portal::sorted::PreparedPortalOutput;

    let start = observe_slow.then(Instant::now);
    let (result, controls) =
        cassie.execute_admitted_pgwire_sql_with_spill(session, query, admission, offer)?;
    let worker = start.map(|start| start.elapsed());
    let mut commit = None;
    // Native pages still execute as this operation. Keep its transaction and
    // registration alive until the last page, then commit in finish_query.
    let committed = if let PreparedPortalOutput::Fitted(result) = &result {
        session.statement_completed(result.affected_rows());
        (finishes_query && transactions::commits_on_statement_worker(session)).then(|| {
            let start = observe_slow.then(Instant::now);
            let committed = cassie.commit_transaction_with_controls(session, &controls);
            commit = start.map(|start| start.elapsed());
            committed
        })
    } else {
        None
    };
    cassie.end_temporary_transaction(session);
    Ok((result, (controls, committed, worker, commit)))
}

/// A failed COMMIT publishes only the error, so keep the tag until its outcome.
async fn write_statement_result(
    cassie: &Arc<Cassie>,
    write_half: &mut (impl AsyncWrite + Unpin),
    session: &CassieSession,
    result: sorted_portal::Output,
    holds_tag: bool,
    (cancellation, controls, trace): (
        &cassie_runtime::controls::QueryCancellationHandle,
        &cassie_runtime::controls::QueryExecutionControls,
        Option<&tracing::Span>,
    ),
) -> Result<Option<OwnedFrameStorage>, Option<Box<PgWireError>>> {
    let tag = match result {
        sorted_portal::Output::Fitted(result) => {
            if !holds_tag {
                let rows = result.row_count();
                write_simple_query_result(write_half, result)
                    .await
                    .map_err(|error| result_pg_error(&error).map(Box::new))?;
                if let Some(trace) = trace {
                    statement_trace::record_scan_result(trace, controls, rows);
                }
                return Ok(None);
            }
            let tag = write_simple_query_rows(write_half, &result)
                .await
                .map_err(|error| result_pg_error(&error).map(Box::new))?;
            if let Some(trace) = trace {
                statement_trace::record_scan_result(trace, controls, result.row_count());
            }
            tag
        }
        sorted_portal::Output::Spilled(reader) => {
            sorted_portal::write_simple(
                cassie,
                write_half,
                session,
                *reader,
                cancellation,
                controls,
            )
            .await?
        }
    };
    if holds_tag {
        return Ok(Some(tag));
    }
    super::response_write::write_terminal(write_half, tag.bytes())
        .await
        .map(|()| None)
        .map_err(|_| None)
}

/// Reports a failed COMMIT that ran on the statement worker in place of the
/// command tag, as `finish_query` reports its own commit failure.
async fn report_worker_commit(
    write_half: &mut (impl AsyncWrite + Unpin),
    session: &CassieSession,
    committed: Option<Result<(), CassieError>>,
) -> Result<(), ()> {
    if let Some(Err(error)) = committed {
        transactions::fail_owned_transaction(session).await;
        write_error_response(write_half, &cassie_pg_error(&error))
            .await
            .map_err(|_| ())?;
    }
    Ok(())
}

fn result_pg_error(error: &std::io::Error) -> Option<PgWireError> {
    if let Some(memory_error) = writers::query_memory_error(error) {
        return Some(cassie_pg_error(memory_error));
    }
    if writers::is_backend_frame_too_large(error) {
        return Some(cassie_pg_error(&CassieError::ResourceLimit(
            error.to_string(),
        )));
    }
    writers::is_row_shape_mismatch(error).then(|| PgWireError::internal(error.to_string()))
}

async fn write_statement_error(
    write_half: &mut (impl AsyncWrite + Unpin),
    trace: &tracing::Span,
    (failure, session, phase): (&Option<FailureEvent>, &CassieSession, &'static str),
    error: &PgWireError,
) -> Result<StatementOutcome, ()> {
    if let Some(failure) = failure {
        failure.emit(session, ("simple_query", phase), error);
    }
    trace.record("db.response.status_code", error.code);
    write_error_response(write_half, error)
        .await
        .map(|()| StatementOutcome::Failed)
        .map_err(|_| ())
}

async fn run_indexed_table_batch(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    (statements, frontend_sql, input_memory): (
        [String; 2],
        String,
        Option<Arc<QueryMemoryReservation>>,
    ),
) -> Result<CassieSession, ()> {
    let operation = session.with_new_wire_operation();
    let registration = state.backend_registration.as_ref().ok_or(())?;
    let cancellation = registration.begin_query();
    let cancellation_handle = cancellation.handle();
    let worker_session = operation.clone();
    let trace = statement_trace::simple_statement_span("CREATE TABLE");
    let result = run_pgwire_blocking(cassie, "pgwire_schema_batch", move |cassie| {
        let _input_memory = input_memory;
        cassie.execute_pgwire_indexed_table_batch(
            &worker_session,
            &statements,
            &frontend_sql,
            &cancellation_handle,
        )
    })
    .instrument(trace.clone())
    .await;
    drop(cancellation);
    if let Err(error) = &result {
        trace.record("otel.status_code", "ERROR");
        trace.record("db.response.status_code", cassie_pg_error(error).code);
    }
    crate::trace_context::finish_span(trace);
    match result {
        Ok(()) => {
            // Only these two command tags are admitted by the batch worker.
            // The completions require no encoding allocation after commit.
            write_half
                .write_all(b"C\0\0\0\x11CREATE TABLE\0C\0\0\0\x11CREATE INDEX\0")
                .await
                .map_err(|_| ())?;
            write_half.flush().await.map_err(|_| ())?;
        }
        Err(error) => {
            runtime.record_pgwire_protocol_error();
            transactions::fail_owned_query(runtime, state, &operation).await;
            write_error_response(write_half, &cassie_pg_error(&error))
                .await
                .map_err(|_| ())?;
        }
    }
    Ok(operation)
}

#[cfg(test)]
thread_local! {
    static NOTICE_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The NOTICE or WARNING PostgreSQL sends before the completion of `parsed`.
/// `standalone` is false for a statement of a multi-statement Simple Query,
/// which PostgreSQL runs inside an implicit transaction block.
pub(super) fn statement_notice(
    cassie: &Cassie,
    session: &CassieSession,
    parsed: &ParsedStatement,
    standalone: bool,
) -> Option<WireNotice> {
    if matches!(parsed.statement, QueryStatement::Select(_)) {
        return None;
    }
    #[cfg(test)]
    NOTICE_CHECKS.set(NOTICE_CHECKS.get() + 1);
    missing_relation_notice(cassie, session, parsed)
        .map(WireNotice::from)
        .or_else(|| {
            cassie
                .create_if_not_exists_skip_notice(session, parsed)
                .map(|skip| WireNotice::notice(skip.code, skip.message))
        })
        .or_else(|| {
            cassie
                .drop_skip_notice(session, parsed)
                .map(|skip| WireNotice::notice(skip.code, skip.message))
        })
        .or_else(|| {
            cassie
                .enum_add_value_skip_notice(session, parsed)
                .map(WireNotice::from)
        })
        .or_else(|| ignored_parameter_notice(parsed))
        .or_else(|| transaction_block_warning(session, parsed, standalone))
        .filter(|notice| is_shown_to(session, notice.severity))
}

/// Names the storage parameters that Cassie accepted without an effect.
fn ignored_parameter_notice(parsed: &ParsedStatement) -> Option<WireNotice> {
    fn names(operation: &AlterTableOperation) -> Vec<&str> {
        match operation {
            AlterTableOperation::IgnoredStorageParameters { names } => {
                names.iter().map(String::as_str).collect()
            }
            AlterTableOperation::Multiple { operations } => {
                operations.iter().flat_map(names).collect()
            }
            _ => Vec::new(),
        }
    }
    let names = match &parsed.statement {
        QueryStatement::CreateTable(statement) => statement
            .ignored_parameters
            .iter()
            .map(String::as_str)
            .collect(),
        QueryStatement::AlterTable(statement) => names(&statement.operation),
        _ => return None,
    };
    (!names.is_empty()).then(|| {
        WireNotice::notice(
            "00000",
            format!(
                "storage parameters without an effect in Cassie: {}",
                names.join(", ")
            ),
        )
    })
}

fn transaction_block_warning(
    session: &CassieSession,
    parsed: &ParsedStatement,
    standalone: bool,
) -> Option<WireNotice> {
    let active = session.is_transaction_active();
    let in_block =
        session.is_transaction_failed() || (active && !session.is_implicit_transaction());
    if in_block {
        let begins = matches!(&parsed.statement, QueryStatement::Transaction(statement)
            if matches!(statement.action, TransactionAction::Begin));
        return (begins && active)
            .then(|| WireNotice::warning("25001", "there is already a transaction in progress"));
    }
    match &parsed.statement {
        QueryStatement::Set(statement) if statement.local && standalone => Some(
            WireNotice::warning("25P01", "SET LOCAL can only be used in transaction blocks"),
        ),
        QueryStatement::SessionObject(crate::sql::ast::SessionObjectStatement::SetConstraints(
            _,
        )) if standalone => Some(WireNotice::warning(
            "25P01",
            "SET CONSTRAINTS can only be used in transaction blocks",
        )),
        QueryStatement::Transaction(statement)
            if !statement.chain
                && (matches!(statement.action, TransactionAction::Rollback)
                    || (!active && matches!(statement.action, TransactionAction::Commit))) =>
        {
            Some(WireNotice::warning(
                "25P01",
                "there is no transaction in progress",
            ))
        }
        _ => None,
    }
}

fn missing_relation_notice(
    cassie: &Cassie,
    session: &CassieSession,
    parsed: &ParsedStatement,
) -> Option<String> {
    match &parsed.statement {
        QueryStatement::DropTable(statement)
            if statement.if_exists
                && !session.transaction_relation_exists(&cassie.catalog, &statement.table) =>
        {
            Some(format!(
                "table \"{}\" does not exist, skipping",
                statement.table
            ))
        }
        QueryStatement::AlterTable(statement)
            if statement.if_exists
                && !matches!(
                    statement.operation,
                    AlterTableOperation::ConfirmOwner { .. }
                )
                && !session.transaction_relation_exists(&cassie.catalog, &statement.table) =>
        {
            Some(format!(
                "relation \"{}\" does not exist, skipping",
                statement.table
            ))
        }
        _ => None,
    }
}
