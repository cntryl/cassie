//! Bind preparation publishes only under the captured frame owner.

use super::{
    bind_parameters, bind_planning, check_prepared_storage_admission, current_catalog_version,
    describe_prepared, descriptors, missing_statement_error, session_vector_oid,
    validate_format_codes, validate_format_count, validate_result_formats, write_bind_complete,
    Arc, AsyncWrite, Cassie, CassieSession, ExtendedQueryError, Portal, RuntimeState, SessionState,
    MAX_PORTALS_PER_CONNECTION,
};
use cassie_runtime::CassieError;

use super::super::trace_parent::RemoteParent;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::try_reserve_vec;
use cassie_runtime::memory::retained::{add, mul};
use std::mem::size_of;

pub(super) struct BindRequest {
    pub(super) portal: String,
    pub(super) statement: String,
    pub(super) parameter_formats: Vec<i16>,
    pub(super) parameters: Vec<Option<Vec<u8>>>,
    pub(super) result_formats: Vec<i16>,
    pub(super) trace_parent: Option<RemoteParent>,
    pub(super) input_memory: Option<QueryMemoryReservation>,
}

pub(super) async fn handle_bind(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    bind: BindRequest,
) -> Result<(), ExtendedQueryError> {
    let BindRequest {
        portal,
        statement,
        parameter_formats,
        parameters,
        result_formats,
        trace_parent,
        input_memory,
    } = bind;
    validate_format_codes(&parameter_formats, "parameter")?;
    validate_format_codes(&result_formats, "result")?;
    let prepared = if let Some(prepared) = state.prepared_statements.get(&statement).cloned() {
        prepared
    } else {
        let sql = cassie
            .pgwire_sql_prepared(session, &statement)?
            .ok_or_else(|| missing_statement_error(&statement))?;
        let parameter_count = sql.parameter_types.len();
        let sql_fingerprint = crate::runtime::sql_fingerprint(&sql.parsed);
        crate::pgwire::protocol::PreparedStatement {
            id: state.next_prepared_id(),
            name: statement.clone().into(),
            query: sql.query,
            parsed: Some(Arc::new(sql.parsed)),
            sql_fingerprint,
            parameter_count,
            parameter_types: Arc::new(sql.parameter_types),
            described: false,
            memory: None,
        }
    };
    if parameters.len() != prepared.parameter_count {
        return Err(ExtendedQueryError::protocol(format!(
            "bind message supplies {} parameters, but prepared statement \"{}\" requires {}",
            parameters.len(),
            prepared.name,
            prepared.parameter_count
        )));
    }
    validate_format_count(parameter_formats.len(), parameters.len(), "parameter")?;
    ensure_bindable_in_transaction(session, &prepared)?;
    reject_duplicate_named_portal(state, session, runtime, &portal)?;
    check_prepared_storage_admission(&cassie, &prepared)?;
    // PostgreSQL decodes the parameters before it revalidates the cached plan,
    // so a malformed value outranks a relation dropped since Parse.
    let vector_oid = session_vector_oid(&cassie, session);
    let user_types = bind_parameters::UserParameters::new(&cassie, session);
    if bind_parameters::need_session(&prepared.parameter_types, &user_types) {
        session.install_temporal_session(&state.portal_memory_controls)?;
    }
    let decoded = bind_parameters::decode(
        (&parameters, &parameter_formats, &prepared.parameter_types),
        &state.portal_memory_controls,
        (vector_oid, Some(user_types)),
    )?;
    validate_bind_result(&cassie, state, session, &prepared, &result_formats).await?;

    drop(parameters);
    drop(parameter_formats);
    let frontend_memory =
        retain_frontend_fields(input_memory, &portal, &statement, &result_formats)?;
    let prepared_id = prepared.id;
    let described = prepared.described;
    let retained_statement = prepared.clone();
    let (decoded, read_view) =
        bind_planning::validate(cassie, session, state, prepared, decoded).await?;
    let parameter_memory = retain_portal_memory(decoded.memory, frontend_memory)?;
    let portal = Portal {
        name: portal,
        statement_name: statement,
        prepared_id,
        params: decoded.values,
        result_formats,
        parameter_memory,
        described,
        suspended: None,
        completed_command: None,
    };

    session
        .try_with_current_operation_owner(|identity| {
            state.reconcile_portals(identity, runtime);
            state.publish_bound_portal(
                portal,
                identity,
                Some(super::super::state::PortalBinding {
                    read_view,
                    statement: retained_statement,
                    trace_parent,
                }),
                runtime,
                MAX_PORTALS_PER_CONNECTION,
            )
        })
        .map_err(|error| ExtendedQueryError::cassie(&error))?
        .map_err(|error| ExtendedQueryError::cassie(&error))?;

    let _ = write_bind_complete(write_half).await;
    Ok(())
}

async fn validate_bind_result(
    cassie: &Arc<Cassie>,
    state: &mut SessionState,
    session: &CassieSession,
    prepared: &crate::pgwire::protocol::PreparedStatement,
    result_formats: &[i16],
) -> Result<(), ExtendedQueryError> {
    if let Some(descriptor) = descriptors::reusable(cassie, session, state, prepared) {
        return validate_result_formats(&descriptor.columns, result_formats)
            .map_err(|error| ExtendedQueryError::protocol_from_io(&error));
    }
    let shape = descriptors::shape_context(cassie, session, prepared);
    let previous_descriptor = state.prepared_result_descriptors.get(&prepared.id).cloned();
    let catalog_version = current_catalog_version(cassie, session);
    let descriptor_is_stale = previous_descriptor.as_ref().is_some_and(|descriptor| {
        session.transaction_catalog_overlay().is_some()
            || descriptor.catalog_version() != catalog_version
    });
    if !result_formats.is_empty() || descriptor_is_stale {
        let columns =
            describe_prepared(Arc::clone(cassie), session.clone(), prepared.clone()).await?;
        descriptors::validate_prepared_result_types(previous_descriptor.as_deref(), &columns)?;
        if let Some(descriptor) = previous_descriptor {
            descriptor.confirm(catalog_version, shape);
        }
        if !result_formats.is_empty() {
            validate_result_formats(&columns, result_formats)
                .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
        }
    }
    Ok(())
}

fn retain_frontend_fields(
    memory: Option<QueryMemoryReservation>,
    portal: &String,
    statement: &String,
    result_formats: &Vec<i16>,
) -> Result<Option<QueryMemoryReservation>, CassieError> {
    let Some(mut memory) = memory else {
        return Ok(None);
    };
    let retained = add(
        add(portal.capacity(), statement.capacity())?,
        mul(result_formats.capacity(), size_of::<i16>())?,
    )?;
    if retained > memory.bytes() {
        return Err(CassieError::ResourceLimit(
            "Bind fields exceeded their frontend admission".into(),
        ));
    }
    memory.shrink_to(retained);
    // The statement and portal indexes both copy the portal name on publication.
    memory.try_grow(mul(portal.len(), 2)?)?;
    Ok(Some(memory))
}

fn retain_portal_memory(
    mut memory: QueryMemoryReservation,
    frontend: Option<QueryMemoryReservation>,
) -> Result<Vec<QueryMemoryReservation>, CassieError> {
    if let Some(frontend) = frontend {
        memory.absorb(frontend);
    }
    if memory.bytes() == 0 {
        return Ok(Vec::new());
    }
    let (mut reservations, owner_memory) = try_reserve_vec(1, &memory)?;
    memory.absorb(owner_memory);
    reservations.push(memory);
    Ok(reservations)
}

fn ensure_bindable_in_transaction(
    session: &CassieSession,
    prepared: &crate::pgwire::protocol::PreparedStatement,
) -> Result<(), ExtendedQueryError> {
    match prepared.parsed.as_deref() {
        Some(parsed) => Cassie::ensure_transaction_recovery(session, parsed)
            .map_err(|error| ExtendedQueryError::cassie(&error)),
        // An empty statement still cannot be bound in an aborted transaction.
        None if session.is_transaction_failed() => Err(ExtendedQueryError::cassie(
            &CassieError::failed_transaction(),
        )),
        None => Ok(()),
    }
}

/// Only the unnamed portal may be replaced silently, as in PostgreSQL.
fn reject_duplicate_named_portal(
    state: &mut SessionState,
    session: &CassieSession,
    runtime: &RuntimeState,
    portal: &str,
) -> Result<(), ExtendedQueryError> {
    if portal.is_empty() {
        return Ok(());
    }
    // Without a captured owner nothing can be published; publication reports that.
    let exists = session
        .try_with_current_operation_owner(|identity| {
            state.reconcile_portals(identity, runtime);
            state.portals.contains_key(portal)
        })
        .unwrap_or(false);
    if exists {
        return Err(ExtendedQueryError::sqlstate(
            "42P03",
            format!("cursor \"{portal}\" already exists"),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "bind/ownership_tests.rs"]
mod ownership_tests;
