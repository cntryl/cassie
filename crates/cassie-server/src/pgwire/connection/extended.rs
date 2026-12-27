#[path = "extended/execute.rs"]
mod execute;
#[path = "extended/sorted_portal.rs"]
pub(super) mod sorted_portal;
#[cfg(all(test, feature = "scratch-held-write-test-hooks"))]
pub(super) use sorted_portal::test_hooks::hold_sort_spill_handoff_for_test;
#[cfg(test)]
pub(super) use sorted_portal::test_hooks::{
    fail_sort_spill_row_write_for_test, refuse_sort_spill_resume_exposure_for_test,
};

use execute::handle_execute;
use tracing::Instrument as _;

#[path = "extended/prepared_state.rs"]
mod prepared_state;
use prepared_state::{
    normalize_parameter_type_oids, reject_result_describe_in_failed_transaction,
    store_prepared_statement, unknown_high_bit_parameter_oid, unknown_high_bit_projection_oid,
    with_function_input_scope,
};

#[path = "extended/parse.rs"]
mod parse;
use parse::{handle_parse, ParseRequest};

#[path = "extended/bind.rs"]
mod bind;
use bind::{handle_bind, BindRequest};

#[path = "extended/bind_planning.rs"]
mod bind_planning;
#[path = "extended/parameter_errors.rs"]
mod parameter_errors;

#[path = "extended/parse_analysis.rs"]
mod parse_analysis;

#[path = "extended/transaction_boundary.rs"]
mod transaction_boundary;

#[cfg(test)]
#[path = "extended/parameter_admission_tests.rs"]
mod parameter_admission_tests;
#[cfg(test)]
#[path = "extended/prepared_descriptor_tests.rs"]
mod prepared_descriptor_tests;
#[cfg(test)]
#[path = "extended/storage_recovery_tests.rs"]
mod storage_recovery_tests;

use std::io;
use std::str;
use std::sync::Arc;

use tokio::io::{AsyncWrite, AsyncWriteExt};

use super::blocking::run_pgwire_blocking;
use super::codecs::validate_result_formats;
use super::errors::{PgWireError, PgWireSeverity};
use super::state::{DescribeTarget, FrontendMessage, HandshakeError, HandshakeState, SessionState};
use super::writers::{
    append_row_description_frame, write_bind_complete, write_close_complete,
    write_empty_query_response, write_error_response, write_no_data, write_parameter_description,
    write_parse_complete, write_ready_for_query,
};
use super::{ConnectionStep, PgwireReader};
use crate::app::Cassie;
use crate::app::CassieSession;
use crate::pgwire::protocol::{Portal, PortalSuspended, PreparedStatement};
use crate::runtime::RuntimeState;
use crate::types::Value;
use cassie_runtime::error::unsupported_sql_error;
use cassie_runtime::CassieError;
use cassie_runtime::ColumnMeta;

#[path = "extended/bind_parameters.rs"]
mod bind_parameters;
#[path = "extended/prepared_portal.rs"]
mod prepared_portal;
use prepared_portal::{execute_prepared_portal, PreparedPortalRequest};
#[path = "extended/portal_state.rs"]
mod portal_state;
#[path = "extended/portal_streaming.rs"]
mod portal_streaming;
#[path = "extended/record_parameters.rs"]
mod record_parameters;
#[path = "extended/text_parameters.rs"]
mod text_parameters;
use portal_state::{take_portal_execution, write_completed_portal, PortalExecution};
use portal_streaming::{
    execute_streaming_portal_page, resume_suspended_portal, streamable_portal_query,
    StreamingPortalPageRequest, SuspendedPortalRequest,
};
use text_parameters::{decode_text_parameter, DecodedTextParameter};

const OID_UNKNOWN: i32 = 705;
const MAX_PORTALS_PER_CONNECTION: usize = 1_024;

#[path = "extended/frontend.rs"]
mod frontend;
pub(super) use frontend::handle_frontend_message;

use frontend::DispatchOutcome;

use super::trace_parent::RemoteParent;

async fn dispatch_message(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    (message, trace_parent, input_memory): (
        FrontendMessage,
        Option<RemoteParent>,
        Option<cassie_runtime::controls::QueryMemoryReservation>,
    ),
) -> Result<DispatchOutcome, ExtendedQueryError> {
    state.sync_sql_deallocations(session, runtime);
    match message {
        FrontendMessage::Parse {
            name,
            query,
            parameter_type_oids,
        } => {
            runtime.record_pgwire_message("parse");
            handle_parse(
                cassie,
                runtime,
                write_half,
                state,
                session,
                ParseRequest {
                    name,
                    query,
                    parameter_type_oids,
                    input_memory: input_memory.map(Arc::new),
                },
            )
            .await?;
        }
        FrontendMessage::Bind {
            portal,
            statement,
            parameter_formats,
            parameters,
            result_formats,
        } => {
            runtime.record_pgwire_message("bind");
            let bind = BindRequest {
                portal,
                statement,
                parameter_formats,
                parameters,
                result_formats,
                trace_parent,
                input_memory,
            };
            handle_bind(cassie, runtime, write_half, state, session, bind).await?;
        }
        FrontendMessage::Describe { target, name } => {
            runtime.record_pgwire_message("describe");
            handle_describe(cassie, write_half, state, session, target, name).await?;
        }
        FrontendMessage::Execute { portal, max_rows } => {
            runtime.record_pgwire_message("execute");
            handle_execute(
                cassie, runtime, write_half, state, session, portal, max_rows,
            )
            .await?;
        }
        FrontendMessage::Close { target, name } => {
            runtime.record_pgwire_message("close");
            handle_close(cassie, runtime, write_half, (state, session), target, name).await?;
        }
        FrontendMessage::Flush => {
            runtime.record_pgwire_message("flush");
            let _ = write_half.flush().await;
        }
        FrontendMessage::Sync => {
            handle_sync(cassie, runtime, write_half, state, session).await?;
        }
        FrontendMessage::Terminate => return Ok(DispatchOutcome::Break),
        FrontendMessage::CopyData(_) | FrontendMessage::CopyDone | FrontendMessage::CopyFail(_) => {
            // A COPY that already failed has sent ErrorResponse and
            // ReadyForQuery while the client may still be streaming. The
            // protocol requires these late copy messages to be dropped
            // silently, exactly as PostgreSQL's main loop does.
            runtime.record_pgwire_message("copy_discarded");
        }
        FrontendMessage::FunctionCall => {
            return Err(ExtendedQueryError::unsupported(
                "function call protocol messages are not supported",
            ));
        }
        FrontendMessage::Unknown => {
            return Err(ExtendedQueryError::protocol(
                "unknown frontend message type",
            ));
        }
    }

    Ok(DispatchOutcome::Continue)
}

pub(super) async fn handle_sync(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
) -> Result<(), ExtendedQueryError> {
    runtime.record_pgwire_message("sync");
    state.portal_owners.discard_unstarted_traces();
    #[cfg(test)]
    super::transactions::observe_portal_cleanup(session);
    let mut trace = state.commit_trace.take_for_commit();
    if session.is_implicit_transaction() {
        if let Some(trace) = &mut trace {
            trace.resume_for_commit();
        }
        let commit = super::transactions::commit_implicit_sync(
            cassie,
            state.backend_registration.as_ref(),
            session,
        );
        let committed = commit
            .instrument(trace.as_ref().map_or_else(
                tracing::Span::current,
                super::statement_trace::CompletedStatement::span,
            ))
            .await;
        super::transactions::finish_commit_trace(trace, committed.as_ref().err());
        if let Err(error) = committed {
            super::transactions::fail_owned_transaction(session).await;
            write_error_response(write_half, &super::errors::cassie_pg_error(&error))
                .await
                .map_err(|error| ExtendedQueryError::write_failed(&error))?;
        }
        super::transactions::clear_owned_idle_portals(runtime, state, session);
    } else {
        super::transactions::finish_commit_trace(trace, None);
    }
    super::transactions::clear_owned_idle_portals(runtime, state, session);
    state.extended_cycle = super::transactions::ExtendedCycle::default();
    let _ = write_sync_ready(write_half, state, session).await;
    Ok(())
}

/// Reports the settings that changed during the cycle, then `ReadyForQuery`.
async fn write_sync_ready(
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
) -> io::Result<()> {
    super::writers::write_changed_parameter_statuses(
        write_half,
        session,
        &mut state.parameter_statuses,
    )
    .await?;
    write_ready_for_query(write_half, session).await
}

fn session_vector_oid(cassie: &Cassie, session: &CassieSession) -> Option<i32> {
    let database = session
        .current_database()
        .unwrap_or(cassie.default_database());
    crate::catalog::object_identity::type_oid_for_database(
        &cassie.catalog,
        database,
        &crate::types::DataType::Vector(None),
    )
    .and_then(|oid| i32::try_from(oid).ok())
}

/// Remember the prepared-DML plan key after a successful Describe so Bind can
/// confirm the target relation it was described against.
fn record_dml_describe_key(
    cassie: &Cassie,
    session: &CassieSession,
    state: &mut SessionState,
    prepared: &PreparedStatement,
) {
    let key = prepared.parsed.as_deref().and_then(|parsed| {
        cassie.prepared_dml_plan_cache_key_for_session(
            session,
            parsed,
            prepared.sql_fingerprint,
            &prepared.parameter_types,
        )
    });
    match key {
        Some(key) => {
            state.dml_plan_cache_keys.insert(prepared.id, key);
        }
        None => {
            state.dml_plan_cache_keys.remove(&prepared.id);
        }
    }
}

async fn handle_describe(
    cassie: Arc<Cassie>,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    target: DescribeTarget,
    name: String,
) -> Result<(), ExtendedQueryError> {
    match target {
        DescribeTarget::Statement => {
            let prepared = state
                .prepared_statements
                .get(&name)
                .cloned()
                .ok_or_else(|| missing_statement_error(&name))?;
            let catalog_version = current_catalog_version(&cassie, session);
            let columns =
                describe_prepared(cassie.clone(), session.clone(), prepared.clone()).await?;
            reject_result_describe_in_failed_transaction(session, &columns)?;
            let previous_descriptor = state.prepared_result_descriptors.get(&prepared.id).cloned();
            validate_prepared_result_types(previous_descriptor.as_deref(), &columns)?;
            let descriptor = match previous_descriptor {
                Some(descriptor) => {
                    descriptor.set_catalog_version(catalog_version);
                    descriptor
                }
                None => retain_prepared_result_descriptor(state, columns, catalog_version)?,
            };
            let row_frame = row_description_or_no_data_frame(
                &descriptor.columns,
                &[],
                returns_row_set(&prepared),
            )?;
            write_parameter_description(write_half, &prepared.parameter_types)
                .await
                .map_err(|error| ExtendedQueryError::write_failed(&error))?;
            write_frame(write_half, &row_frame).await?;
            record_dml_describe_key(&cassie, session, state, &prepared);
            if let Some(statement) = state.prepared_statements.get_mut(&name) {
                statement.described = true;
            }
            state
                .prepared_result_descriptors
                .insert(prepared.id, descriptor);
        }
        DescribeTarget::Portal => {
            if !state.portals.contains_key(&name)
                && describe_sql_cursor(write_half, session, &name).await?
            {
                return Ok(());
            }
            let portal = state
                .portals
                .get(&name)
                .map(PortalExecution::from)
                .ok_or_else(|| missing_portal_error(&name))?;
            let prepared = prepared_for_portal(state, &portal)?;
            let prepared_id = prepared.id;
            let returns_row_set = returns_row_set(&prepared);
            let catalog_version = current_catalog_version(&cassie, session);
            let columns =
                describe_prepared(cassie.clone(), session.clone(), prepared.clone()).await?;
            reject_result_describe_in_failed_transaction(session, &columns)?;
            let previous_descriptor = state.prepared_result_descriptors.get(&prepared_id).cloned();
            validate_prepared_result_types(previous_descriptor.as_deref(), &columns)?;
            let descriptor = match previous_descriptor {
                Some(descriptor) => {
                    descriptor.set_catalog_version(catalog_version);
                    descriptor
                }
                None => retain_prepared_result_descriptor(state, columns, catalog_version)?,
            };
            let row_frame = row_description_or_no_data_frame(
                &descriptor.columns,
                &portal.result_formats,
                returns_row_set,
            )?;
            write_frame(write_half, &row_frame).await?;
            record_dml_describe_key(&cassie, session, state, &prepared);
            if let Some(portal) = state.portals.get_mut(&name) {
                portal.described = true;
            }
            state
                .prepared_result_descriptors
                .insert(prepared_id, descriptor);
        }
    }

    Ok(())
}

/// Describes the SQL cursor `name`, which PostgreSQL lists with its portals.
/// `false` when there is none.
async fn describe_sql_cursor(
    write_half: &mut (impl AsyncWrite + Unpin),
    session: &CassieSession,
    name: &str,
) -> Result<bool, ExtendedQueryError> {
    let Some(columns) = session.sql_cursor_columns(name) else {
        return Ok(false);
    };
    reject_result_describe_in_failed_transaction(session, &columns)?;
    // A `BINARY` cursor's rows are sent as text, so no format is named.
    let row_frame = row_description_or_no_data_frame(&columns, &[], true)?;
    write_frame(write_half, &row_frame).await?;
    Ok(true)
}

async fn handle_close(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    (state, session): (&mut SessionState, &CassieSession),
    target: DescribeTarget,
    name: String,
) -> Result<(), ExtendedQueryError> {
    // PostgreSQL: "It is not an error to issue Close against a nonexistent
    // statement or portal name." A missing name still answers CloseComplete
    // and leaves the rest of the pipelined batch running.
    match target {
        DescribeTarget::Statement => {
            if let Some(id) = state
                .prepared_statements
                .get(&name)
                .map(|prepared| prepared.id)
            {
                let owned_session = session.clone();
                let owned_name = name.clone();
                run_pgwire_blocking(cassie, "pgwire_forget_prepared", move |worker_cassie| {
                    #[cfg(not(test))]
                    drop(worker_cassie);
                    owned_session.forget_wire_prepared(&owned_name, id)?;
                    #[cfg(test)]
                    prepared_state::registry_publication_tests::after_registry(
                        &worker_cassie,
                        &owned_session,
                    );
                    Ok(())
                })
                .await
                .map_err(|error| ExtendedQueryError::cassie(&error))?;
                session
                    .try_with_current_operation_owner(|_| {
                        let prepared = state
                            .remove_prepared_statement(&name)
                            .expect("checked prepared statement");
                        runtime.record_pgwire_prepared_delta(-1);
                        state.release_prepared_descriptor(prepared.id);
                    })
                    .map_err(|error| ExtendedQueryError::cassie(&error))?;
            }
        }
        DescribeTarget::Portal => {
            let retired = session
                .try_with_current_operation_owner(|_| {
                    let retired = state.sorted_portal.take(&name);
                    if state.remove_portal(&name).is_some() {
                        runtime.record_pgwire_portal_delta(-1);
                    }
                    retired
                })
                .map_err(|error| ExtendedQueryError::cassie(&error))?;
            if let Some(retired) = retired {
                if let Some(cancellation) = retired.cancellation.as_ref() {
                    state.clear_query_cancellation(cancellation);
                }
                retired
                    .retire()
                    .await
                    .map_err(|error| ExtendedQueryError::cassie(&error))?;
            }
        }
    }
    let _ = write_close_complete(write_half).await;
    Ok(())
}

async fn describe_prepared(
    cassie: Arc<Cassie>,
    session: CassieSession,
    prepared: PreparedStatement,
) -> Result<Vec<ColumnMeta>, ExtendedQueryError> {
    check_prepared_storage_admission(&cassie, &prepared)?;
    let Some(parsed) = prepared.parsed.as_deref().cloned() else {
        return Ok(Vec::new());
    };
    run_pgwire_blocking(cassie, "pgwire_describe", move |cassie| {
        let retained = prepared;
        cassie.describe_pgwire_parsed_statement_for_session(
            &session,
            parsed,
            retained.sql_fingerprint,
            &retained.parameter_types,
        )
    })
    .await
    .map_err(|error| ExtendedQueryError::cassie(&error))
}

fn check_prepared_storage_admission(
    cassie: &Cassie,
    prepared: &PreparedStatement,
) -> Result<(), ExtendedQueryError> {
    match &prepared.parsed {
        Some(parsed) => cassie.check_storage_statement_admission(&parsed.statement),
        None => cassie.check_storage_recovery_required(),
    }
    .map_err(|error| ExtendedQueryError::cassie(&error))
}

fn validate_prepared_result_types(
    previous: Option<&crate::pgwire::protocol::PreparedResultDescriptor>,
    columns: &[ColumnMeta],
) -> Result<(), ExtendedQueryError> {
    let Some(previous) = previous else {
        return Ok(());
    };
    let unchanged = previous.columns.len() == columns.len()
        && previous
            .columns
            .iter()
            .zip(columns)
            .all(|(previous, current)| {
                previous.name == current.name
                    && previous.type_oid == current.type_oid
                    && previous.typlen == current.typlen
                    && previous.atttypmod == current.atttypmod
            });
    if unchanged {
        return Ok(());
    }
    Err(ExtendedQueryError {
        pg_error: Box::new(PgWireError::new(
            PgWireSeverity::Error,
            "0A000",
            "cached plan must not change result type",
        )),
        record_protocol_error: false,
    })
}

fn retain_prepared_result_descriptor(
    state: &SessionState,
    columns: Vec<ColumnMeta>,
    catalog_version: u64,
) -> Result<std::sync::Arc<crate::pgwire::protocol::PreparedResultDescriptor>, ExtendedQueryError> {
    let retained_bytes = columns
        .capacity()
        .checked_mul(std::mem::size_of::<ColumnMeta>())
        .and_then(|bytes| {
            columns.iter().try_fold(bytes, |total, column| {
                total
                    .checked_add(column.name.capacity())
                    .and_then(|total| total.checked_add(column.data_type.capacity()))
            })
        })
        .and_then(|bytes| {
            bytes.checked_add(std::mem::size_of::<
                crate::pgwire::protocol::PreparedResultDescriptor,
            >())
        })
        .and_then(|bytes| {
            bytes.checked_add(std::mem::size_of::<(
                u64,
                std::sync::Arc<crate::pgwire::protocol::PreparedResultDescriptor>,
            )>())
        })
        .and_then(|bytes| bytes.checked_add(2 * std::mem::size_of::<usize>()))
        .ok_or_else(|| {
            ExtendedQueryError::cassie(&CassieError::ResourceLimit(
                "prepared result descriptor memory estimate overflowed".to_owned(),
            ))
        })?;
    let memory = state
        .portal_memory_controls
        .reserve_query_memory(retained_bytes)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    Ok(std::sync::Arc::new(
        crate::pgwire::protocol::PreparedResultDescriptor {
            columns,
            catalog_version: std::sync::atomic::AtomicU64::new(catalog_version),
            _memory: memory,
        },
    ))
}

fn current_catalog_version(cassie: &Cassie, session: &CassieSession) -> u64 {
    session
        .transaction_catalog_version()
        .unwrap_or_else(|| cassie.catalog.version())
}

fn prepared_for_portal(
    state: &SessionState,
    portal: &PortalExecution,
) -> Result<PreparedStatement, ExtendedQueryError> {
    if let Some(prepared) = state.portal_statements.get(&portal.name) {
        if prepared.id == portal.prepared_id {
            return Ok(prepared.clone());
        }
    }
    let prepared = state
        .prepared_statements
        .get(&portal.statement_name)
        .cloned()
        .ok_or_else(|| missing_statement_error(&portal.statement_name))?;
    if prepared.id != portal.prepared_id {
        return Err(missing_portal_error(&portal.name));
    }
    Ok(prepared)
}

/// Whether the statement is a `SELECT`, whose `RowDescription` exists even
/// when it declares no columns (`SELECT FROM t`).
fn returns_row_set(prepared: &PreparedStatement) -> bool {
    prepared.parsed.as_deref().is_some_and(|parsed| {
        matches!(parsed.statement, crate::sql::ast::QueryStatement::Select(_))
    })
}

fn row_description_or_no_data_frame(
    columns: &[ColumnMeta],
    result_formats: &[i16],
    returns_row_set: bool,
) -> Result<Vec<u8>, ExtendedQueryError> {
    let mut frame = Vec::new();
    if columns.is_empty() && !returns_row_set {
        return Ok(frame);
    }
    append_row_description_frame(&mut frame, columns, result_formats)
        .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
    Ok(frame)
}

async fn write_frame(
    write_half: &mut (impl AsyncWrite + Unpin),
    frame: &[u8],
) -> Result<(), ExtendedQueryError> {
    if frame.is_empty() {
        write_no_data(write_half)
            .await
            .map_err(|error| ExtendedQueryError::write_failed(&error))?;
        return Ok(());
    }
    write_half
        .write_all(frame)
        .await
        .map_err(|error| ExtendedQueryError::write_failed(&error))?;
    write_half
        .flush()
        .await
        .map_err(|error| ExtendedQueryError::write_failed(&error))
}

fn validate_format_codes(formats: &[i16], label: &str) -> Result<(), ExtendedQueryError> {
    if formats.iter().all(|format| matches!(*format, 0 | 1)) {
        return Ok(());
    }
    Err(ExtendedQueryError::protocol(format!(
        "unsupported {label} format code"
    )))
}

fn validate_format_count(
    format_count: usize,
    parameter_count: usize,
    label: &str,
) -> Result<(), ExtendedQueryError> {
    if format_count == 0 || format_count == 1 || format_count == parameter_count {
        return Ok(());
    }
    Err(ExtendedQueryError::protocol(format!(
        "unsupported {label} format count"
    )))
}

fn format_for_index(formats: &[i16], index: usize) -> i16 {
    match formats.len() {
        0 => 0,
        1 => formats[0],
        _ => formats[index],
    }
}

fn decode_parameter(
    parameter: Option<&[u8]>,
    format: i16,
    oid: i32,
    index: usize,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<DecodedTextParameter, ExtendedQueryError> {
    decode_parameter_with_vector(parameter, format, oid, index, controls, false)
}

fn decode_parameter_with_vector(
    parameter: Option<&[u8]>,
    format: i16,
    oid: i32,
    index: usize,
    controls: &cassie_runtime::controls::QueryExecutionControls,
    is_vector: bool,
) -> Result<DecodedTextParameter, ExtendedQueryError> {
    if let Some(oid) = unknown_high_bit_parameter_oid(oid) {
        return Err(ExtendedQueryError::unknown_type_oid(oid));
    }
    let Some(parameter) = parameter else {
        return Ok(DecodedTextParameter {
            value: Value::Null,
            memory: None,
        });
    };
    if format == 0 {
        return decode_text_parameter(parameter, oid, controls);
    }
    if matches!(oid, 114 | 3802) {
        return decode_binary_json_parameter(parameter, oid, index, controls);
    }
    let bytes = super::codecs::input_memory::binary(parameter, i64::from(oid), is_vector)?;
    let memory = controls.reserve_query_memory(bytes)?;
    let value = decode_binary_parameter_with_vector(parameter, oid, index, is_vector)?;
    DecodedTextParameter::admitted(value, memory)
}

fn decode_binary_json_parameter(
    parameter: &[u8],
    oid: i32,
    index: usize,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<DecodedTextParameter, ExtendedQueryError> {
    let text = if oid == 3802 {
        let Some((&version, body)) = parameter.split_first() else {
            return decode_binary_parameter(parameter, oid, index)
                .map(DecodedTextParameter::unaccounted);
        };
        if version != 1 {
            return decode_binary_parameter(parameter, oid, index)
                .map(DecodedTextParameter::unaccounted);
        }
        match std::str::from_utf8(body) {
            Ok(text) => text,
            Err(_) => {
                return decode_binary_parameter(parameter, oid, index)
                    .map(DecodedTextParameter::unaccounted);
            }
        }
    } else {
        match std::str::from_utf8(parameter) {
            Ok(text) => text,
            Err(_) => {
                return decode_binary_parameter(parameter, oid, index)
                    .map(DecodedTextParameter::unaccounted);
            }
        }
    };

    let parsed = match cassie_runtime::accounted::json_arena::parse_value(text.as_bytes(), controls)
    {
        Ok(parsed) => parsed,
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error)) => {
            return Err(ExtendedQueryError::cassie(&error));
        }
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Invalid) => {
            return decode_binary_parameter(parameter, oid, index)
                .map(DecodedTextParameter::unaccounted);
        }
    };
    if oid == 3802 {
        crate::types::jsonb::validate(parsed.get()).map_err(|error| {
            ExtendedQueryError::cassie(&cassie_runtime::CassieError::TypeInput(error))
        })?;
    }
    let (value, memory) = parsed.into_parts();
    Ok(DecodedTextParameter {
        value: Value::Json(value),
        memory: Some(memory),
    })
}

pub(super) fn benchmark_decode_parameter(
    parameter: &[u8],
    format: i16,
    oid: i32,
) -> Result<Value, String> {
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    decode_parameter(Some(parameter), format, oid, 0, &controls)
        .map(|parameter| parameter.value)
        .map_err(|error| error.pg_error.message.clone())
}

fn decode_binary_parameter(
    parameter: &[u8],
    oid: i32,
    index: usize,
) -> Result<Value, ExtendedQueryError> {
    decode_binary_parameter_with_vector(parameter, oid, index, false)
}

fn decode_binary_parameter_with_vector(
    parameter: &[u8],
    oid: i32,
    index: usize,
    is_vector: bool,
) -> Result<Value, ExtendedQueryError> {
    super::codecs::binary_to_value_with_vector(parameter, i64::from(oid), is_vector).map_err(
        |error| {
            if super::codecs::temporal_scalar_excess(&error) {
                ExtendedQueryError {
                    pg_error: Box::new(PgWireError::new(
                        PgWireSeverity::Error,
                        "22P03",
                        format!(
                            "incorrect binary data format in bind parameter {}",
                            index + 1
                        ),
                    )),
                    record_protocol_error: false,
                }
            } else {
                ExtendedQueryError::protocol_from_io(&error)
            }
        },
    )
}

fn missing_statement_error(name: &str) -> ExtendedQueryError {
    ExtendedQueryError::sqlstate(
        "26000",
        format!("prepared statement \"{name}\" does not exist"),
    )
}

fn missing_portal_error(name: &str) -> ExtendedQueryError {
    ExtendedQueryError {
        pg_error: Box::new(PgWireError::invalid_cursor_name(format!(
            "portal \"{name}\" does not exist"
        ))),
        record_protocol_error: false,
    }
}

#[derive(Debug)]
pub(super) struct ExtendedQueryError {
    pg_error: Box<PgWireError>,
    record_protocol_error: bool,
}

impl ExtendedQueryError {
    fn unknown_type_oid(oid: i32) -> Self {
        let oid = u32::from_be_bytes(oid.to_be_bytes());
        Self {
            pg_error: Box::new(PgWireError::internal(format!(
                "cache lookup failed for type {oid}"
            ))),
            record_protocol_error: false,
        }
    }

    fn protocol(message: impl Into<String>) -> Self {
        Self {
            pg_error: Box::new(PgWireError::protocol(message)),
            record_protocol_error: true,
        }
    }

    fn sqlstate(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            pg_error: Box::new(PgWireError::new(PgWireSeverity::Error, code, message)),
            record_protocol_error: false,
        }
    }

    fn unsupported(message: impl Into<String>) -> Self {
        let error = CassieError::Unsupported(message.into());
        Self::cassie(&error)
    }

    fn cassie(error: &CassieError) -> Self {
        Self {
            pg_error: Box::new(PgWireError::from_cassie_error(PgWireSeverity::Error, error)),
            record_protocol_error: false,
        }
    }

    fn admitted_parameter_error(error: Result<PgWireError, CassieError>) -> Self {
        match error {
            Ok(error) => Self {
                pg_error: Box::new(error),
                record_protocol_error: false,
            },
            Err(CassieError::ResourceLimit(message)) => Self {
                pg_error: Box::new(PgWireError::new(PgWireSeverity::Error, "53200", message)),
                record_protocol_error: false,
            },
            Err(error) => Self::cassie(&error),
        }
    }

    fn protocol_from_io(error: &io::Error) -> Self {
        if let Some(error) = super::writers::query_memory_error(error) {
            return Self::cassie(error);
        }
        if super::writers::is_backend_frame_too_large(error) {
            return Self::cassie(&CassieError::ResourceLimit(error.to_string()));
        }
        if super::writers::is_row_shape_mismatch(error) {
            return Self {
                pg_error: Box::new(PgWireError::internal(error.to_string())),
                record_protocol_error: false,
            };
        }
        if let Some(sqlstate) = super::codecs::binary_error_sqlstate(error) {
            return Self {
                pg_error: Box::new(PgWireError::new(
                    PgWireSeverity::Error,
                    sqlstate,
                    error.to_string(),
                )),
                record_protocol_error: false,
            };
        }
        if error.kind() == io::ErrorKind::Unsupported {
            return Self::unsupported(error.to_string());
        }
        Self::protocol(error.to_string())
    }

    fn write_failed(error: &io::Error) -> Self {
        Self {
            pg_error: Box::new(PgWireError::protocol(format!(
                "failed to write pgwire response: {error}"
            ))),
            record_protocol_error: true,
        }
    }
}

impl From<CassieError> for ExtendedQueryError {
    fn from(error: CassieError) -> Self {
        Self::cassie(&error)
    }
}

#[path = "extended/scalar_errors.rs"]
mod scalar_errors;
