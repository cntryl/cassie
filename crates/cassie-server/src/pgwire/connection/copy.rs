use super::blocking::wait_for_worker_until_shutdown;
use super::frontend_input::DispatchAdmission;
use super::state::SessionState;
use super::writers::write_command_complete;
use super::{
    cassie_pg_error, read_frontend_message, run_pgwire_blocking, write_copy_data, write_copy_done,
    write_copy_in_response, write_copy_out_response, write_error_response, write_notice_response,
    write_ready_for_query, Arc, AsyncWrite, Cassie, CassieSession, FrontendMessage, HandshakeError,
    PgWireError, PgWireSeverity, PgwireReader, MAX_FRONTEND_MESSAGE_BYTES,
};
use crate::sql::ast::CopyStatement;
use cassie_catalog::object_identity::quote_identifier;
use cassie_runtime::CassieError;
use std::collections::HashMap;

#[path = "copy/diagnostics.rs"]
mod diagnostics;
use diagnostics::{write_copy_jsonb_diagnostic_with_length, write_copy_unknown_column_with_length};

#[path = "copy/binding.rs"]
mod binding;
#[path = "copy/execute.rs"]
mod execute;
#[path = "copy/filter.rs"]
mod filter;
#[cfg(test)]
#[path = "copy/filter_text.rs"]
mod filter_text;
#[path = "copy/input.rs"]
mod input;
#[path = "copy/input_read.rs"]
mod input_read;
#[path = "copy/input_text.rs"]
mod input_text;
#[path = "copy/output.rs"]
mod output;
#[path = "copy/payload_owner.rs"]
mod payload_owner;
#[path = "copy/request.rs"]
mod request;
#[path = "copy/statement.rs"]
pub(super) mod statement;
#[path = "copy/to_stdout.rs"]
mod to_stdout;

#[cfg(test)]
#[path = "copy/binding_accounting_test_hooks.rs"]
mod binding_accounting_test_hooks;
#[cfg(test)]
#[path = "copy/binding_authority_accounting_tests.rs"]
mod binding_authority_accounting_tests;
#[cfg(test)]
#[path = "copy/origin_failure_authority_tests.rs"]
mod origin_failure_authority_tests;
#[cfg(test)]
#[path = "copy/outer_failure_tests.rs"]
mod outer_failure_tests;

#[cfg(test)]
#[path = "copy/cancellation_tests.rs"]
pub(super) mod cancellation_tests;

#[cfg(test)]
#[path = "copy/payload_limit_tests.rs"]
mod payload_limit_tests;

#[cfg(test)]
#[path = "copy/diagnostic_tests.rs"]
mod diagnostic_tests;

#[cfg(test)]
#[path = "copy/stale_entry_tests.rs"]
mod stale_entry_tests;

#[cfg(test)]
#[path = "copy/input_binary_header_tests.rs"]
mod input_binary_header_tests;
#[cfg(test)]
#[path = "copy/input_text_tests.rs"]
mod input_text_tests;

#[cfg(test)]
#[path = "copy/output_tests.rs"]
mod output_tests;

use binding::CopyFromBinding;
use input_read::{read_admitted_copy_message, CopyReadOutcome};
#[cfg(test)]
use input_read::{read_copy_frontend_message, select_copy_read};
use to_stdout::{handle_simple_copy_to_stdout, CopySource};

use payload_owner::{copy_payload_exceeds_limit, CopyPayload};
use request::{CopyDirection, CopyRequest};

pub(super) enum SimpleCopyOutcome {
    Handled,
    NotCopy,
    ConnectionClosed,
}

pub(super) async fn handle_simple_copy_candidate(
    cassie: Arc<Cassie>,
    runtime: &crate::runtime::RuntimeState,
    state: &mut SessionState,
    session: &CassieSession,
    sql: &str,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
) -> SimpleCopyOutcome {
    if can_skip_copy_probe(&cassie, session, sql) {
        return SimpleCopyOutcome::NotCopy;
    }
    let streaming = super::simple_query::is_streaming_copy(sql);
    let operation_session = streaming.then(|| session.with_new_wire_operation());
    let session = operation_session.as_ref().unwrap_or(session);
    if streaming {
        super::transactions::capture_protocol_owner(session).await;
    }
    if streaming && cassie.ensure_session_database_access(session).is_err() {
        super::transactions::fail_owned_query(runtime, state, session).await;
        return write_copy_error(
            write_half,
            session,
            &cassie_pg_error(&CassieError::InsufficientPrivilege),
        )
        .await;
    }
    if streaming {
        session.stream_started(sql);
    }
    let cancellation = state
        .backend_registration
        .as_ref()
        .filter(|_| streaming)
        .map(crate::runtime::PgwireBackendRegistration::begin_query);
    let handle = cancellation
        .as_ref()
        .map(crate::runtime::PgwireQueryCancellationGuard::handle);
    let outcome = try_handle_simple_copy_query(
        cassie,
        session.clone(),
        sql,
        &mut state.parameter_statuses,
        handle.as_ref(),
        (reader, admission),
        write_half,
    )
    .await;
    drop(cancellation);
    if matches!(outcome, SimpleCopyOutcome::Handled) {
        super::transactions::clear_owned_idle_portals(runtime, state, session);
    }
    outcome
}

/// The negative COPY worker also sweeps deferred schema cleanup before SQL
/// preflight. Skip it only when that sweep would already be a no-op.
fn can_skip_copy_probe(cassie: &Cassie, session: &CassieSession, sql: &str) -> bool {
    // The splitter can retain leading whitespace. Inspect a bounded prefix
    // only. Neither COPY nor a database transfer can start with these tokens.
    let bytes = sql.as_bytes();
    let Some(start) = bytes
        .iter()
        .take(32)
        .position(|byte| !byte.is_ascii_whitespace())
    else {
        return false;
    };
    let statement = &bytes[start..];
    let ordinary = [b"SELECT".as_slice(), b"WITH"].into_iter().any(|keyword| {
        statement
            .get(keyword.len())
            .is_some_and(u8::is_ascii_whitespace)
            && statement[..keyword.len()].eq_ignore_ascii_case(keyword)
    });
    if !ordinary
        || session.transaction_status_snapshot() != crate::app::SessionTransactionStatus::Idle
        || cassie.check_storage_recovery_required().is_err()
    {
        return false;
    }
    // An injected worker refusal must still precede even a malformed SELECT.
    #[cfg(debug_assertions)]
    if super::blocking::retryable_failure_armed(cassie) {
        return false;
    }
    #[cfg(test)]
    if super::wire_lifecycle_tests::read_dispatch::take_clean_observation(cassie) {
        return true;
    }
    cassie.midge.schema_cleanup_check_generation().is_none()
}

fn binding_context(cassie: &Cassie, session: &CassieSession) -> cassie_binder::BindingContext {
    let database = session
        .current_database()
        .unwrap_or(cassie.default_database())
        .to_string();
    let search_path = cassie.binding_search_path(session);
    if cassie.database_catalog_enforced() {
        cassie_binder::BindingContext::scoped(database, search_path)
    } else {
        cassie_binder::BindingContext::unscoped(database, search_path)
    }
}

pub(super) async fn try_handle_simple_copy_query(
    cassie: Arc<Cassie>,
    session: CassieSession,
    sql: &str,
    parameter_statuses: &mut HashMap<String, String>,
    cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
) -> SimpleCopyOutcome {
    if super::simple_query::is_streaming_copy(sql) {
        if let Err(error) = cassie.check_storage_recovery_required() {
            return write_copy_error(write_half, &session, &cassie_pg_error(&error)).await;
        }
    }
    if let Some(command) = parse_database_copy_command(sql) {
        return handle_database_copy(cassie, session, command, (reader, admission), write_half)
            .await;
    }
    let bound = match bind_copy_request(cassie.clone(), session.clone(), sql, cancellation.cloned())
        .await
    {
        Ok(Some(bound)) => bound,
        Ok(None) => return SimpleCopyOutcome::NotCopy,
        Err(error) => {
            return write_copy_error(write_half, &session, &cassie_pg_error(&error)).await
        }
    };

    if session.is_implicit_transaction() {
        let error = cassie_pg_error(&CassieError::Unsupported(
            "table COPY cannot join pending implicit SQL work".to_owned(),
        ));
        return write_copy_error(write_half, &session, &error).await;
    }
    if session.is_transaction_failed() {
        let error = cassie_pg_error(&CassieError::failed_transaction());
        return write_copy_error(write_half, &session, &error).await;
    }

    match bound {
        BoundCopyRequest::From(request, _statement, binding) => {
            let column_count = binding.operation.copy_response_column_count();
            if write_copy_in_response(
                write_half,
                column_count,
                output::response_format(request.format),
            )
            .await
            .is_err()
            {
                return SimpleCopyOutcome::ConnectionClosed;
            }
            if Box::pin(handle_simple_copy_from_stdin(
                Arc::clone(&cassie),
                *binding,
                session,
                request,
                cancellation.cloned(),
                (reader, admission),
                write_half,
            ))
            .await
            {
                SimpleCopyOutcome::Handled
            } else {
                SimpleCopyOutcome::ConnectionClosed
            }
        }
        BoundCopyRequest::To(request, query) => {
            handle_simple_copy_to_stdout(
                cassie,
                session,
                request,
                query,
                parameter_statuses,
                cancellation.cloned(),
                write_half,
            )
            .await
        }
    }
}

async fn bind_copy_request(
    cassie: Arc<Cassie>,
    session: CassieSession,
    sql: &str,
    cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
) -> Result<Option<BoundCopyRequest>, CassieError> {
    let sql = sql.to_string();
    let session_for_parse = session.clone();
    run_pgwire_blocking(cassie, "pgwire_copy_parse", move |cassie| {
        let Some(request) = request::parse_copy_request(&sql)? else {
            return Ok(None);
        };
        cassie.check_storage_recovery_required()?;
        match request.direction {
            CopyDirection::FromStdin => {
                bind_copy_from_stdin(&cassie, &session_for_parse, request, cancellation).map(Some)
            }
            CopyDirection::ToStdout => {
                bind_copy_to_stdout(&cassie, &session_for_parse, request).map(Some)
            }
        }
    })
    .await
}

fn bind_copy_from_stdin(
    cassie: &Cassie,
    session: &CassieSession,
    request: CopyRequest,
    cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
) -> Result<BoundCopyRequest, CassieError> {
    let binding_sql = request
        .table_binding_sql()
        .ok_or_else(|| CassieError::Parse("COPY FROM STDIN requires a table target".to_string()))?;
    let force_null = engine_force_selection(&request.force_null);
    let force_not_null = engine_force_selection(&request.force_not_null);
    let operation = crate::app::transport::copy::CopyFromOperation::bind(
        cassie,
        session,
        &binding_sql,
        &force_null,
        &force_not_null,
        cancellation,
    )?;
    if let Some(predicate) = request.where_clause.as_deref() {
        crate::app::transport::copy::check_where_parameters(predicate)?;
    }
    let statement = operation.statement().clone();
    #[cfg(test)]
    let test_context = (
        Arc::clone(operation.cassie_for_test()),
        operation.controls().clone(),
        operation.authority_for_test(),
    );
    Ok(BoundCopyRequest::From(
        request,
        Box::new(statement),
        Box::new(CopyFromBinding {
            operation,
            #[cfg(test)]
            cassie: test_context.0,
            #[cfg(test)]
            controls: test_context.1,
            #[cfg(test)]
            authority: test_context.2,
        }),
    ))
}

fn engine_force_selection(
    selection: &request::ColumnSelection,
) -> crate::app::transport::copy::CopyForceSelection {
    match selection {
        request::ColumnSelection::None => crate::app::transport::copy::CopyForceSelection::None,
        request::ColumnSelection::All => crate::app::transport::copy::CopyForceSelection::All,
        request::ColumnSelection::Columns(names) => {
            crate::app::transport::copy::CopyForceSelection::Columns(names.clone())
        }
    }
}

fn bind_copy_to_stdout(
    cassie: &Cassie,
    session: &CassieSession,
    request: CopyRequest,
) -> Result<BoundCopyRequest, CassieError> {
    let context = binding_context(cassie, session);
    let table_columns = match &request.target {
        request::CopyTarget::Table {
            relation, columns, ..
        } => {
            let resolved =
                crate::sql::binder::resolve_relation_name(relation, &cassie.catalog, &context)?;
            let generated = crate::app::generated_column_names(&cassie.catalog, &resolved);
            for column in columns {
                crate::app::refuse_generated_copy(&generated, column)?;
            }
            let schema = cassie.catalog.get_schema(&resolved);
            schema.filter(|_| columns.is_empty()).map(|schema| {
                schema
                    .fields
                    .iter()
                    .filter(|field| !generated.contains(&field.name))
                    .map(|field| quote_identifier(&field.name))
                    .collect::<Vec<_>>()
            })
        }
        request::CopyTarget::Query(_) => None,
    };
    let query_sql = request.query_sql(table_columns.as_deref());
    let parsed = cassie.parse_statement_for_session(Some(session), &query_sql)?;
    if !matches!(
        &parsed.statement,
        crate::sql::ast::QueryStatement::Select(_)
    ) {
        return Err(CassieError::Unsupported(
            "COPY TO STDOUT requires a SELECT query".to_string(),
        ));
    }
    session.authorize_statement(&parsed.statement)?;
    cassie.authorize_role_object_access(session, &parsed.statement)?;
    Cassie::ensure_transaction_recovery(session, &parsed)?;
    session.mark_transaction_query();
    Ok(BoundCopyRequest::To(
        request,
        (query_sql, Box::new(parsed.statement)),
    ))
}

enum BoundCopyRequest {
    From(CopyRequest, Box<CopyStatement>, Box<CopyFromBinding>),
    To(CopyRequest, CopySource),
}

#[derive(Debug, Clone)]
enum DatabaseCopyCommand {
    Backup { source: String },
    Restore { target: String },
}

fn parse_database_copy_command(sql: &str) -> Option<DatabaseCopyCommand> {
    let tokens = sql
        .trim()
        .trim_end_matches(';')
        .split_whitespace()
        .collect::<Vec<_>>();
    if tokens.len() == 5
        && tokens[0].eq_ignore_ascii_case("backup")
        && tokens[1].eq_ignore_ascii_case("database")
        && tokens[3].eq_ignore_ascii_case("to")
        && tokens[4].eq_ignore_ascii_case("stdout")
    {
        return Some(DatabaseCopyCommand::Backup {
            source: tokens[2].to_string(),
        });
    }
    if tokens.len() == 5
        && tokens[0].eq_ignore_ascii_case("restore")
        && tokens[1].eq_ignore_ascii_case("database")
        && tokens[3].eq_ignore_ascii_case("from")
        && tokens[4].eq_ignore_ascii_case("stdin")
    {
        return Some(DatabaseCopyCommand::Restore {
            target: tokens[2].to_string(),
        });
    }
    None
}

async fn handle_database_copy(
    cassie: Arc<Cassie>,
    session: CassieSession,
    command: DatabaseCopyCommand,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
) -> SimpleCopyOutcome {
    let database = match &command {
        DatabaseCopyCommand::Backup { source } => source,
        DatabaseCopyCommand::Restore { target } => target,
    };
    let can_access_database = cassie
        .catalog
        .get_role(&session.user)
        .is_some_and(|role| role.can_access_database(database));
    if !can_access_database || session.is_authenticated_read_only() {
        let error = cassie_pg_error(&CassieError::InsufficientPrivilege);
        return write_copy_error(write_half, &session, &error).await;
    }
    if session.is_transaction_failed() || session.is_transaction_active() {
        let error = cassie_pg_error(&CassieError::Unsupported(
            "database backup and restore are not supported inside an explicit transaction"
                .to_string(),
        ));
        return write_copy_error(write_half, &session, &error).await;
    }

    match command {
        DatabaseCopyCommand::Backup { source } => {
            handle_database_backup(cassie, session, source, write_half).await
        }
        DatabaseCopyCommand::Restore { target } => {
            handle_database_restore(cassie, session, target, (reader, admission), write_half).await
        }
    }
}

/// Ends a COPY-family statement with `ErrorResponse` + `ReadyForQuery`.
///
/// Any statement error aborts an open explicit transaction, so the status byte
/// reports `E` and `COMMIT` cannot apply work issued after the failure. Copy
/// messages the client is still streaming are dropped by the main message
/// loop, as the protocol requires once the backend has left copy-in mode.
async fn write_copy_error(
    write_half: &mut (impl AsyncWrite + Unpin),
    session: &CassieSession,
    error: &PgWireError,
) -> SimpleCopyOutcome {
    statement::record_failure(error.code);
    fail_copy_transaction(session).await;
    if write_error_response(write_half, error).await.is_err()
        || write_ready_for_query(write_half, session).await.is_err()
    {
        SimpleCopyOutcome::ConnectionClosed
    } else {
        SimpleCopyOutcome::Handled
    }
}

async fn fail_copy_transaction(session: &CassieSession) {
    super::transactions::fail_owned_transaction(session).await;
}

async fn handle_database_backup(
    cassie: Arc<Cassie>,
    session: CassieSession,
    source: String,
    write_half: &mut (impl AsyncWrite + Unpin),
) -> SimpleCopyOutcome {
    let stream = run_pgwire_blocking(
        cassie.clone(),
        "pgwire_database_backup_begin",
        move |cassie| cassie.begin_database_backup(&source),
    )
    .await;
    let mut stream = match stream {
        Ok(stream) => stream,
        Err(error) => {
            return write_copy_error(write_half, &session, &cassie_pg_error(&error)).await
        }
    };
    // The backup image is streamed as a single text-format column.
    if write_copy_out_response(write_half, 1, 0).await.is_err() {
        return SimpleCopyOutcome::ConnectionClosed;
    }
    loop {
        let result =
            run_pgwire_blocking(cassie.clone(), "pgwire_database_backup_chunk", move |_| {
                let chunk = stream.next_chunk()?;
                Ok((stream, chunk))
            })
            .await;
        match result {
            Ok((next_stream, Some(chunk))) => {
                stream = next_stream;
                if write_copy_data(write_half, &chunk).await.is_err() {
                    return SimpleCopyOutcome::ConnectionClosed;
                }
            }
            Ok((_, None)) => {
                if write_copy_done(write_half).await.is_err()
                    || write_command_complete(write_half, "BACKUP").await.is_err()
                    || write_ready_for_query(write_half, &session).await.is_err()
                {
                    return SimpleCopyOutcome::ConnectionClosed;
                }
                return SimpleCopyOutcome::Handled;
            }
            Err(error) => {
                return write_copy_error(write_half, &session, &cassie_pg_error(&error)).await;
            }
        }
    }
}

async fn handle_database_restore(
    cassie: Arc<Cassie>,
    session: CassieSession,
    target: String,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
) -> SimpleCopyOutcome {
    let restore = run_pgwire_blocking(
        cassie.clone(),
        "pgwire_database_restore_begin",
        move |cassie| cassie.begin_database_restore(&target),
    )
    .await;
    let restore = match restore {
        Ok(restore) => restore,
        Err(error) => {
            return write_copy_error(write_half, &session, &cassie_pg_error(&error)).await
        }
    };
    if write_copy_in_response(write_half, 1, 0).await.is_err() {
        return SimpleCopyOutcome::ConnectionClosed;
    }

    consume_database_restore(cassie, session, restore, (reader, admission), write_half).await
}

async fn consume_database_restore(
    cassie: Arc<Cassie>,
    session: CassieSession,
    mut restore: crate::app::DatabaseRestoreSession,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
) -> SimpleCopyOutcome {
    loop {
        let message = admission.read_more(read_frontend_message(reader)).await;
        let message = message.unwrap_or(Err(HandshakeError::Closed));
        let error = match message {
            Ok(FrontendMessage::CopyData(chunk)) => {
                if admission.refused() {
                    let _ = abort_database_restore(cassie, restore).await;
                    return SimpleCopyOutcome::ConnectionClosed;
                }
                match push_database_restore_chunk(cassie.clone(), restore, chunk).await {
                    Ok(Ok(next_restore)) => {
                        restore = next_restore;
                        continue;
                    }
                    Ok(Err((next_restore, error))) => {
                        let _ = abort_database_restore(cassie.clone(), next_restore).await;
                        cassie_pg_error(&error)
                    }
                    Err(error) => cassie_pg_error(&error),
                }
            }
            // The protocol ignores Flush and Sync while in copy-in mode.
            Ok(FrontendMessage::Flush | FrontendMessage::Sync) => continue,
            Ok(FrontendMessage::CopyDone) => {
                if admission.refused() {
                    let _ = abort_database_restore(cassie, restore).await;
                    return SimpleCopyOutcome::ConnectionClosed;
                }
                return finish_database_restore(cassie, session, restore, write_half).await;
            }
            Ok(FrontendMessage::CopyFail(message)) => {
                let _ = abort_database_restore(cassie, restore).await;
                PgWireError::new(
                    PgWireSeverity::Error,
                    "57014",
                    format!("RESTORE failed: {message}"),
                )
            }
            Ok(FrontendMessage::Terminate) | Err(HandshakeError::Closed) => {
                let _ = abort_database_restore(cassie, restore).await;
                return SimpleCopyOutcome::ConnectionClosed;
            }
            Err(HandshakeError::Fatal(message)) => {
                let _ = abort_database_restore(cassie, restore).await;
                let _ =
                    write_error_response(write_half, &PgWireError::fatal_protocol(message)).await;
                return SimpleCopyOutcome::ConnectionClosed;
            }
            Ok(_)
            | Err(
                HandshakeError::Invalid(_)
                | HandshakeError::InvalidEncoding(_)
                | HandshakeError::Oversize(_),
            ) => {
                let _ = abort_database_restore(cassie, restore).await;
                PgWireError::protocol("unexpected frontend message during RESTORE FROM STDIN")
            }
        };
        return write_copy_error(write_half, &session, &error).await;
    }
}

async fn push_database_restore_chunk(
    cassie: Arc<Cassie>,
    restore: crate::app::DatabaseRestoreSession,
    chunk: Vec<u8>,
) -> Result<
    Result<crate::app::DatabaseRestoreSession, (crate::app::DatabaseRestoreSession, CassieError)>,
    CassieError,
> {
    let result = run_pgwire_blocking(cassie, "pgwire_database_restore_chunk", move |_| {
        let mut restore = restore;
        let pushed = restore.push_chunk(&chunk);
        Ok((restore, pushed))
    })
    .await;
    match result {
        Ok((restore, Ok(()))) => Ok(Ok(restore)),
        Ok((restore, Err(error))) => Ok(Err((restore, error))),
        Err(error) => Err(error),
    }
}

async fn finish_database_restore(
    cassie: Arc<Cassie>,
    session: CassieSession,
    restore: crate::app::DatabaseRestoreSession,
    write_half: &mut (impl AsyncWrite + Unpin),
) -> SimpleCopyOutcome {
    let result = run_pgwire_blocking(
        cassie.clone(),
        "pgwire_database_restore_finish",
        move |_| {
            let mut restore = restore;
            let finished = restore.finish();
            Ok((restore, finished))
        },
    )
    .await;
    let error = match result {
        Ok((_, Ok(()))) => {
            if write_command_complete(write_half, "RESTORE").await.is_err()
                || write_ready_for_query(write_half, &session).await.is_err()
            {
                return SimpleCopyOutcome::ConnectionClosed;
            }
            return SimpleCopyOutcome::Handled;
        }
        Ok((restore, Err(error))) => {
            let _ = abort_database_restore(cassie, restore).await;
            error
        }
        Err(error) => error,
    };
    write_copy_error(write_half, &session, &cassie_pg_error(&error)).await
}

async fn abort_database_restore(
    cassie: Arc<Cassie>,
    mut restore: crate::app::DatabaseRestoreSession,
) -> Result<(), cassie_runtime::CassieError> {
    run_pgwire_blocking(cassie, "pgwire_database_restore_abort", move |_| {
        restore.abort()
    })
    .await
}

/// Buffers one `COPY ... FROM STDIN` stream and ingests it at `CopyDone`.
///
/// The whole stream is applied as one atomic batch, so the buffered payload
/// is bounded by `MAX_FRONTEND_MESSAGE_BYTES`; exceeding it is a resource
/// limit (`54000`), not a protocol violation. Returns `false` when the
/// connection must close.
async fn handle_simple_copy_from_stdin(
    cassie: Arc<Cassie>,
    binding: CopyFromBinding,
    session: CassieSession,
    request: CopyRequest,
    cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
    (reader, admission): (&mut PgwireReader, &DispatchAdmission<'_>),
    write_half: &mut (impl AsyncWrite + Unpin),
) -> bool {
    let mut payload = match CopyPayload::new(binding.controls()) {
        Ok(payload) => payload,
        Err(error) => {
            return matches!(
                write_copy_error(write_half, &session, &cassie_pg_error(&error)).await,
                SimpleCopyOutcome::Handled
            )
        }
    };

    let error = loop {
        let read = read_admitted_copy_message(
            cancellation.as_ref(),
            binding.controls().deadline,
            binding.controls(),
            reader,
        );
        let Some(read) = admission.read_more(read).await else {
            return false;
        };
        let (message, _frame_memory) = match read {
            CopyReadOutcome::Canceled => break cassie_pg_error(&CassieError::QueryCanceled),
            CopyReadOutcome::DeadlineIdle => break cassie_pg_error(&CassieError::DeadlineExceeded),
            CopyReadOutcome::DeadlinePartial => return false,
            CopyReadOutcome::FramingInvalid => return write_fatal_framing(write_half).await,
            CopyReadOutcome::Resource(error) => break cassie_pg_error(&error),
            CopyReadOutcome::AdmittedMessage(Ok((message, memory))) => (Ok(message), Some(memory)),
            CopyReadOutcome::AdmittedMessage(Err(error)) => (Err(error), None),
            #[cfg(test)]
            CopyReadOutcome::Message(_) => {
                unreachable!("admitted reader always retains frame memory")
            }
        };
        match message {
            Ok(FrontendMessage::CopyData(chunk)) => {
                if admission.refused() {
                    return false;
                }
                if let Err(error) = append_copy_chunk(
                    &mut payload,
                    &chunk,
                    binding.controls(),
                    cancellation.as_ref(),
                ) {
                    break cassie_pg_error(&error);
                }
                #[cfg(test)]
                cancellation_tests::signal_copy_payload_buffered();
            }
            // The protocol ignores Flush and Sync while in copy-in mode.
            Ok(FrontendMessage::Flush | FrontendMessage::Sync) => {}
            Ok(FrontendMessage::CopyDone) => {
                if admission.refused() {
                    return false;
                }
                return finish_simple_copy(
                    cassie,
                    binding,
                    session,
                    request,
                    payload,
                    cancellation,
                    write_half,
                )
                .await;
            }
            Ok(FrontendMessage::CopyFail(message)) => {
                return write_copy_fail(write_half, &session, &message, binding.controls()).await;
            }
            Ok(FrontendMessage::Terminate) | Err(HandshakeError::Closed) => return false,
            Ok(_) => {
                break PgWireError::protocol("unexpected frontend message during COPY FROM STDIN");
            }
            Err(HandshakeError::Fatal(message)) => {
                return write_fatal_framing_message(write_half, message).await;
            }
            Err(HandshakeError::InvalidEncoding(message)) => {
                break PgWireError::new(PgWireSeverity::Error, "22021", message);
            }
            Err(HandshakeError::Oversize(message)) => {
                break PgWireError::new(PgWireSeverity::Error, "54000", message);
            }
            Err(HandshakeError::Invalid(error)) => {
                break PgWireError::protocol(format!("invalid COPY message: {error}"));
            }
        }
    };
    drop(payload);
    matches!(
        write_copy_error(write_half, &session, &error).await,
        SimpleCopyOutcome::Handled
    )
}

fn append_copy_chunk(
    payload: &mut CopyPayload,
    chunk: &[u8],
    controls: &cassie_runtime::controls::QueryExecutionControls,
    cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
) -> Result<(), CassieError> {
    if cancellation.is_some_and(cassie_runtime::controls::QueryCancellationHandle::is_canceled) {
        return Err(CassieError::QueryCanceled);
    }
    if copy_payload_exceeds_limit(payload.len(), chunk.len(), MAX_FRONTEND_MESSAGE_BYTES) {
        return Err(CassieError::ResourceLimit(format!(
            "COPY FROM STDIN payload exceeds {MAX_FRONTEND_MESSAGE_BYTES} bytes"
        )));
    }
    payload.append(chunk, controls)
}

async fn write_copy_fail(
    write_half: &mut (impl AsyncWrite + Unpin),
    session: &CassieSession,
    message: &str,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> bool {
    let error = match payload_owner::copy_fail_message(message, controls) {
        Ok((message, _error_memory)) => PgWireError::new(PgWireSeverity::Error, "57014", message),
        Err(error) => cassie_pg_error(&error),
    };
    matches!(
        write_copy_error(write_half, session, &error).await,
        SimpleCopyOutcome::Handled
    )
}

/// Reports an unrecoverable COPY framing error as FATAL and ends the connection.
async fn write_fatal_framing(write_half: &mut (impl AsyncWrite + Unpin)) -> bool {
    write_fatal_framing_message(write_half, "invalid message length".to_string()).await
}

async fn write_fatal_framing_message(
    write_half: &mut (impl AsyncWrite + Unpin),
    message: String,
) -> bool {
    let _ = write_error_response(write_half, &PgWireError::fatal_protocol(message)).await;
    false
}

async fn finish_simple_copy(
    cassie: Arc<Cassie>,
    binding: CopyFromBinding,
    session: CassieSession,
    request: CopyRequest,
    payload: CopyPayload,
    cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
    write_half: &mut (impl AsyncWrite + Unpin),
) -> bool {
    let session_for_copy = session.clone();
    let controls_for_error = binding.controls().clone();
    // A WHERE clause is evaluated on a query worker, waited for like any statement.
    let wait = cancellation
        .as_ref()
        .filter(|_| request.where_clause.is_some())
        .map(|cancellation| binding.operation.wait_for_worker(cancellation));
    let result = match wait_for_worker_until_shutdown(wait).await {
        Ok(worker) => {
            super::blocking::run_pgwire_blocking_with_error(
                Arc::clone(&cassie),
                "pgwire_copy_from_stdin",
                move |cassie| {
                    #[cfg(test)]
                    let _pressure =
                        super::wire_lifecycle_tests::copy_write_pressure::install_on_worker(
                            binding.operation.cassie_for_test(),
                        );
                    let operation = &binding.operation;
                    let copied = operation.on_worker(worker, || {
                        operation.with_publication_scope(|controls| {
                            execute::execute_decoded_operation(
                                &session_for_copy,
                                &request,
                                operation,
                                payload.as_slice(),
                                cancellation.as_ref(),
                                controls,
                            )
                        })
                    });
                    cassie.end_temporary_copy(&session_for_copy);
                    copied
                },
            )
            .await
        }
        Err(error) => Err(error.into()),
    };
    #[cfg(test)]
    super::wire_failure_test_hooks::after_worker(&cassie, &session);
    match result {
        Ok(completion) => {
            for notice in &completion.notices {
                if write_notice_response(write_half, notice).await.is_err() {
                    return false;
                }
            }
            session.statement_completed(cassie_runtime::result::tag_rows(&completion.command));
            write_command_complete(write_half, &completion.command)
                .await
                .is_ok()
                && write_ready_for_query(write_half, &session).await.is_ok()
        }
        Err(crate::app::transport::copy::CopyOperationError::Cassie(error)) => {
            let mut diagnostic = cassie_pg_error(&error);
            if matches!(error, CassieError::CopyWritePressureDeadlineExceeded) {
                diagnostic.detail = Some(
                    "Storage write pressure exhausted the COPY deadline. This batch was not applied; retry after write pressure clears."
                        .to_owned(),
                );
            }
            matches!(
                write_copy_error(write_half, &session, &diagnostic).await,
                SimpleCopyOutcome::Handled
            )
        }
        Err(crate::app::transport::copy::CopyOperationError::Undefined(name, _memory)) => {
            write_copy_unknown_column_with_length(
                write_half,
                &session,
                &name,
                name.len(),
                &controls_for_error,
            )
            .await
        }
        Err(crate::app::transport::copy::CopyOperationError::Jsonb(owner)) => {
            let handled = write_copy_jsonb_diagnostic_with_length(
                write_half,
                &session,
                owner.as_str(),
                owner.as_str().len(),
                &controls_for_error,
            )
            .await;
            drop(owner);
            handled
        }
    }
}

#[cfg(all(test, feature = "replay-benchmark-observation"))]
#[path = "copy/native_policy_tests.rs"]
mod native_policy_tests;
