//! Cancellable Parse admission before prepared-statement publication.

use super::{
    normalize_parameter_type_oids, parse_analysis, run_pgwire_blocking, store_prepared_statement,
    unsupported_sql_error, write_parse_complete, Arc, AsyncWrite, Cassie, CassieSession,
    ExtendedQueryError, PreparedStatement, RuntimeState, SessionState,
};
use crate::runtime::PgwireQueryCancellationGuard;
use crate::sql::ParsedStatement;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;

const MAX_PREPARED_STATEMENTS_PER_CONNECTION: usize = 1_024;

pub(super) struct ParseRequest {
    pub(super) name: String,
    pub(super) query: String,
    pub(super) parameter_type_oids: Vec<i32>,
    pub(super) input_memory: Option<Arc<QueryMemoryReservation>>,
}

pub(super) async fn handle_parse(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    request: ParseRequest,
) -> Result<(), ExtendedQueryError> {
    let ParseRequest {
        name,
        query,
        parameter_type_oids,
        input_memory,
    } = request;
    admit_recovery_parse(&cassie, &query)?;
    validate_prepared_name(state, session, &name)?;
    let split_memory = input_memory
        .as_ref()
        .map(|memory| {
            memory.try_sibling(super::super::simple_query::split_workspace_bytes(&query)?)
        })
        .transpose()?;
    let statement_count = statement_count(&query)?;
    drop(split_memory);
    if statement_count == Some(0) {
        return store_empty_parse(
            &cassie,
            runtime,
            write_half,
            state,
            session,
            ParseRequest {
                name,
                query,
                parameter_type_oids,
                input_memory,
            },
        )
        .await;
    }
    if let Some(error) = unsupported_sql_error(&query) {
        if session.is_authenticated_read_only() {
            return Err(ExtendedQueryError::cassie(
                &CassieError::InsufficientPrivilege,
            ));
        }
        return Err(ExtendedQueryError::cassie(&error));
    }

    runtime.record_sql_parse();
    let mut parsed = cassie.parse_statement_for_session(Some(session), &query)?;
    Cassie::ensure_transaction_recovery(session, &parsed)?;
    session
        .authorize_statement(&parsed.statement)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    cassie
        .authorize_role_object_access(session, &parsed.statement)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    let controls = runtime.query_controls(std::time::Instant::now());
    let admitted = admit_without_waiting(
        &cassie,
        session,
        &mut parsed,
        &parameter_type_oids,
        &controls,
    )?;
    let (parsed, parameter_types) = if let Some(parameter_types) = admitted {
        (parsed, parameter_types)
    } else {
        let cancellation = state
            .backend_registration
            .as_ref()
            .ok_or_else(|| ExtendedQueryError::protocol("backend is not registered"))?
            .begin_query();
        admit_on_worker(
            &cassie,
            session,
            cancellation,
            parsed,
            parameter_type_oids,
            input_memory.clone(),
        )
        .await?
    };
    let sql_fingerprint = crate::runtime::sql_fingerprint(&parsed);
    let prepared = retain_prepared(
        state,
        (name, query),
        Some(parsed),
        parameter_types,
        sql_fingerprint,
    )?;
    store_prepared_statement(Arc::clone(&cassie), session, runtime, state, prepared).await?;

    let _ = write_parse_complete(write_half).await;
    Ok(())
}

/// Counts the statements in `query`; a prepared statement holds at most one.
fn statement_count(query: &str) -> Result<Option<usize>, ExtendedQueryError> {
    let count = super::super::simple_query::split_simple_query(query)
        .ok()
        .map(|statements| statements.len());
    if count.is_some_and(|count| count > 1) {
        return Err(ExtendedQueryError::sqlstate(
            "42601",
            "cannot insert multiple commands into a prepared statement",
        ));
    }
    Ok(count)
}

fn admit_recovery_parse(cassie: &Cassie, query: &str) -> Result<(), ExtendedQueryError> {
    if let Err(error) = cassie.check_storage_recovery_required() {
        if crate::sql::parser::parse_terminal_transaction_control(query).is_none() {
            return Err(ExtendedQueryError::cassie(&error));
        }
    }
    Ok(())
}

async fn store_empty_parse(
    cassie: &Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    request: ParseRequest,
) -> Result<(), ExtendedQueryError> {
    let parameter_types = normalize_parameter_type_oids(&request.parameter_type_oids);
    let _input_memory = request.input_memory;
    let prepared = retain_prepared(
        state,
        (request.name, request.query),
        None,
        parameter_types,
        0,
    )?;
    store_prepared_statement(Arc::clone(cassie), session, runtime, state, prepared).await?;
    let _ = write_parse_complete(write_half).await;
    Ok(())
}

fn retain_prepared(
    state: &mut SessionState,
    (name, query): (String, String),
    parsed: Option<ParsedStatement>,
    parameter_types: Vec<i32>,
    sql_fingerprint: u64,
) -> Result<PreparedStatement, ExtendedQueryError> {
    use cassie_runtime::memory::retained::{add, mul};
    use std::mem::size_of;

    let controls = &state.portal_memory_controls;
    let ast = parsed
        .as_ref()
        .map(|parsed| crate::sql::parse_analysis::retained_prepared_bytes(parsed, controls))
        .transpose()?
        .unwrap_or_default();
    let text = add(mul(name.len(), 2)?, query.len())?;
    let oids = add(
        size_of::<Vec<i32>>(),
        mul(parameter_types.capacity(), size_of::<i32>())?,
    )?;
    let headers = 4 * 2 * size_of::<usize>() + size_of::<QueryMemoryReservation>();
    let bytes = add(add(ast, text)?, add(oids, headers)?)?;
    let memory = controls.reserve_query_memory(bytes)?;
    let id = state.next_prepared_id();
    Ok(PreparedStatement {
        id,
        name: name.into(),
        query: query.into(),
        parsed: parsed.map(Arc::new),
        sql_fingerprint,
        parameter_count: parameter_types.len(),
        parameter_types: Arc::new(parameter_types),
        described: false,
        memory: Some(Arc::new(memory)),
    })
}

fn validate_prepared_name(
    state: &SessionState,
    session: &CassieSession,
    name: &str,
) -> Result<(), ExtendedQueryError> {
    if !name.is_empty() && state.prepared_statements.contains_key(name) {
        return Err(ExtendedQueryError::sqlstate(
            "42P05",
            format!("prepared statement \"{name}\" already exists"),
        ));
    }
    if !name.is_empty() && session.has_sql_prepared(name) {
        return Err(ExtendedQueryError::cassie(&CassieError::from(
            cassie_runtime::error::SessionObjectError::duplicate_prepared(name),
        )));
    }
    if !state.prepared_statements.contains_key(name)
        && state.prepared_statements.len() >= MAX_PREPARED_STATEMENTS_PER_CONNECTION
    {
        return Err(ExtendedQueryError::cassie(&CassieError::ResourceLimit(
            "prepared statement limit exceeded".to_string(),
        )));
    }
    Ok(())
}

/// Admits the statement on this network thread, unless it must first capture
/// its view or wait for a schema change. A schema change can hold the catalog
/// for a whole index build (#2075).
fn admit_without_waiting(
    cassie: &Cassie,
    session: &CassieSession,
    parsed: &mut ParsedStatement,
    parameter_type_oids: &[i32],
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<i32>>, ExtendedQueryError> {
    if session.repeatable_read_capture_generation().is_some() {
        return Ok(None);
    }
    // The admission takes the same guard again, which cannot block then.
    let Some(_catalog) = cassie.try_hold_catalog_publication() else {
        return Ok(None);
    };
    admit(cassie, session, parsed, parameter_type_oids, controls).map(Some)
}

/// Admits the statement on a blocking thread, where it can wait until it is
/// canceled or its statement timeout ends.
async fn admit_on_worker(
    cassie: &Arc<Cassie>,
    session: &CassieSession,
    cancellation: PgwireQueryCancellationGuard,
    mut parsed: ParsedStatement,
    parameter_type_oids: Vec<i32>,
    input_memory: Option<Arc<QueryMemoryReservation>>,
) -> Result<(ParsedStatement, Vec<i32>), ExtendedQueryError> {
    let operation = if session.repeatable_read_capture_generation().is_some() {
        "pgwire_parse_snapshot"
    } else {
        "pgwire_parse_wait"
    };
    let handle = cancellation.handle();
    let session = session.clone();
    run_pgwire_blocking(Arc::clone(cassie), operation, move |cassie| {
        let _input_memory = input_memory;
        let started = std::time::Instant::now();
        let mut controls = cassie
            .runtime()
            .query_controls_with_cancellation(started, handle);
        session.apply_statement_timeout(&mut controls, started);
        let result = cassie
            .prepare_transaction_analysis_view(&session, &parsed, false, &controls)
            .map_err(ExtendedQueryError::from)
            .and_then(|()| {
                admit(
                    &cassie,
                    &session,
                    &mut parsed,
                    &parameter_type_oids,
                    &controls,
                )
            })
            .map(|parameter_types| (parsed, parameter_types));
        cassie.runtime().record_query_memory(&controls);
        Ok(result)
    })
    .await
    .map_err(|error| ExtendedQueryError::cassie(&error))?
}

fn admit(
    cassie: &Cassie,
    session: &CassieSession,
    parsed: &mut ParsedStatement,
    parameter_type_oids: &[i32],
    controls: &QueryExecutionControls,
) -> Result<Vec<i32>, ExtendedQueryError> {
    parse_analysis::admit(cassie, session, parsed, parameter_type_oids, controls)?
        .into_vec()
        .map_err(|error| ExtendedQueryError::parameter_admission(error, controls))
}
