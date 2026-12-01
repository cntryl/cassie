//! Cancellable Parse admission before prepared-statement publication.

use super::{
    normalize_parameter_type_oids, parse_analysis, run_pgwire_blocking, store_prepared_statement,
    unsupported_sql_error, write_parse_complete, Arc, AsyncWrite, Cassie, CassieError,
    CassieSession, ExtendedQueryError, PreparedStatement, RuntimeState, SessionState,
};

const MAX_PREPARED_STATEMENTS_PER_CONNECTION: usize = 1_024;

pub(super) struct ParseRequest {
    pub(super) name: String,
    pub(super) query: String,
    pub(super) parameter_type_oids: Vec<i32>,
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
    } = request;
    admit_recovery_parse(&cassie, &query)?;
    validate_prepared_name(state, session, &name)?;
    let statement_count = statement_count(&query)?;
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
    let parsed = cassie.parse_statement_for_session(Some(session), &query)?;
    Cassie::ensure_transaction_recovery(session, &parsed)?;
    session
        .authorize_statement(&parsed.statement)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    cassie
        .authorize_role_object_access(session, &parsed.statement)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    let (parsed, parameter_types) = if session.repeatable_read_capture_generation().is_some() {
        let registration = state
            .backend_registration
            .as_ref()
            .ok_or_else(|| ExtendedQueryError::protocol("backend is not registered"))?;
        let cancellation = registration.begin_query();
        let handle = cancellation.handle();
        let session = session.clone();
        run_pgwire_blocking(
            Arc::clone(&cassie),
            "pgwire_parse_snapshot",
            move |cassie| {
                let started = std::time::Instant::now();
                let mut controls = crate::runtime::QueryExecutionControls::with_cancellation(
                    &cassie.runtime().limits(),
                    started,
                    handle,
                );
                session.apply_statement_timeout(&mut controls, started);
                let result = (|| {
                    cassie
                        .prepare_transaction_analysis_view(&session, &parsed, false, &controls)?;
                    admit(&cassie, &session, parsed, &parameter_type_oids, &controls)
                })();
                cassie.runtime().record_query_memory(&controls);
                Ok(result)
            },
        )
        .await
        .map_err(|error| ExtendedQueryError::cassie(&error))??
    } else {
        let controls = runtime.query_controls(std::time::Instant::now());
        admit(&cassie, session, parsed, &parameter_type_oids, &controls)?
    };
    let sql_fingerprint = crate::runtime::sql_fingerprint(&parsed);
    let id = state.next_prepared_id();
    store_prepared_statement(
        Arc::clone(&cassie),
        session,
        runtime,
        state,
        PreparedStatement {
            id,
            name,
            query: query.into(),
            parsed: Some(Arc::new(parsed)),
            sql_fingerprint,
            parameter_count: parameter_types.len(),
            parameter_types,
            described: false,
        },
    )
    .await?;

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
    let id = state.next_prepared_id();
    store_prepared_statement(
        Arc::clone(cassie),
        session,
        runtime,
        state,
        PreparedStatement {
            id,
            name: request.name,
            query: request.query.into(),
            parsed: None,
            sql_fingerprint: 0,
            parameter_count: parameter_types.len(),
            parameter_types,
            described: false,
        },
    )
    .await?;
    let _ = write_parse_complete(write_half).await;
    Ok(())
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
            crate::app::SessionObjectError::duplicate_prepared(name),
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

fn admit(
    cassie: &Cassie,
    session: &CassieSession,
    mut parsed: crate::sql::ParsedStatement,
    parameter_type_oids: &[i32],
    controls: &crate::runtime::QueryExecutionControls,
) -> Result<(crate::sql::ParsedStatement, Vec<i32>), ExtendedQueryError> {
    let admitted =
        parse_analysis::admit(cassie, session, &mut parsed, parameter_type_oids, controls)?;
    let parameter_types = admitted
        .into_vec()
        .map_err(|error| ExtendedQueryError::parameter_admission(error, controls))?;
    Ok((parsed, parameter_types))
}
