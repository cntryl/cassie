//! Ordered statement execution within an accepted Simple Query boundary.

use super::state::SessionState;
use super::writers::WireNotice;
use super::{
    cassie_pg_error, execute_simple_statement, transactions, write_empty_query_response,
    write_error_response, AsyncWrite, AsyncWriteExt, Cassie, CassieSession,
};
use crate::runtime::RuntimeState;
use crate::sql::ast::{ParsedStatement, QueryStatement, TransactionAction};
use std::sync::Arc;
use tracing::Instrument as _;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

mod trace_parent;

pub(super) async fn run_batch(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    query: (Vec<String>, String),
    parsed: Vec<ParsedStatement>,
) -> Result<CassieSession, ()> {
    let (statements, frontend_sql) = query;
    if crate::app::is_indexed_table_batch(&parsed) {
        let statements = statements.try_into().map_err(|_| ())?;
        return run_indexed_table_batch(
            cassie,
            runtime,
            write_half,
            state,
            session,
            statements,
            frontend_sql,
        )
        .await;
    }
    let frontend_sql: Arc<str> = frontend_sql.into();
    let mut operation = session.with_new_wire_operation();
    if statements.is_empty() {
        transactions::capture_protocol_owner(&operation).await;
        write_empty_query_response(write_half)
            .await
            .map_err(|_| ())?;
    }
    let standalone = statements.len() == 1;
    for (statement, parsed) in statements.into_iter().zip(parsed) {
        operation = session.with_new_wire_operation();
        let session = &operation;
        let notice = statement_notice(&cassie, session, &parsed, standalone);
        if !session.is_transaction_active()
            && !session.is_transaction_failed()
            && transactions::eligible(&parsed, &cassie.catalog)
        {
            if let Err(error) = session
                .begin_implicit_transaction_for_operation(session.operation_failure_authority())
            {
                let _ = write_error_response(write_half, &cassie_pg_error(&error)).await;
                break;
            }
        }
        let trace = tracing::info_span!(
            target: "cassie::otel",
            "pgwire.simple_query",
            otel.kind = "server",
            otel.status_code = tracing::field::Empty,
        );
        if standalone && !trace.is_disabled() {
            if let Some(parent) = trace_parent::leading_remote_parent(&frontend_sql) {
                let _ = trace.set_parent(parent);
            }
        }
        let result = execute_simple_statement(
            cassie.clone(),
            runtime,
            write_half,
            state,
            session,
            (statement, Arc::clone(&frontend_sql)),
            notice,
        )
        .instrument(trace.clone())
        .await;
        if !matches!(result, Ok(true)) {
            trace.record("otel.status_code", "ERROR");
        }
        if !result? {
            transactions::fail_owned_query(runtime, state, session).await;
            break;
        }
    }
    Ok(operation)
}

async fn run_indexed_table_batch(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    statements: [String; 2],
    frontend_sql: String,
) -> Result<CassieSession, ()> {
    let operation = session.with_new_wire_operation();
    let registration = state.backend_registration.as_ref().ok_or(())?;
    let cancellation = registration.begin_query();
    let cancellation_handle = cancellation.handle();
    let worker_session = operation.clone();
    let result = super::run_pgwire_blocking(cassie, "pgwire_schema_batch", move |cassie| {
        cassie.execute_pgwire_indexed_table_batch(
            &worker_session,
            &statements,
            &frontend_sql,
            &cancellation_handle,
        )
    })
    .await;
    drop(cancellation);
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

/// The NOTICE or WARNING PostgreSQL sends before the completion of `parsed`.
/// `standalone` is false for a statement of a multi-statement Simple Query,
/// which PostgreSQL runs inside an implicit transaction block.
pub(super) fn statement_notice(
    cassie: &Cassie,
    session: &CassieSession,
    parsed: &ParsedStatement,
    standalone: bool,
) -> Option<WireNotice> {
    missing_relation_notice(cassie, session, parsed)
        .map(WireNotice::from)
        .or_else(|| {
            cassie
                .create_if_not_exists_skip_notice(session, parsed)
                .map(|skip| WireNotice::notice(skip.code, skip.message))
        })
        .or_else(|| {
            cassie
                .enum_add_value_skip_notice(session, parsed)
                .map(WireNotice::from)
        })
        .or_else(|| transaction_block_warning(session, parsed, standalone))
}

fn transaction_block_warning(
    session: &CassieSession,
    parsed: &ParsedStatement,
    standalone: bool,
) -> Option<WireNotice> {
    let in_block = session.is_transaction_failed()
        || (session.is_transaction_active() && !session.is_implicit_transaction());
    if in_block {
        return None;
    }
    match &parsed.statement {
        QueryStatement::Set(statement) if statement.local && standalone => Some(
            WireNotice::warning("25P01", "SET LOCAL can only be used in transaction blocks"),
        ),
        QueryStatement::Transaction(statement)
            if !statement.chain && matches!(statement.action, TransactionAction::Rollback) =>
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
