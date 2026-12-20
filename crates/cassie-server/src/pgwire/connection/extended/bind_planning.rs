//! Cancellable planning before a portal or `BindComplete` can become visible.
use super::bind_parameters::DecodedParameters;
use super::{
    run_pgwire_blocking, Arc, Cassie, CassieSession, ExtendedQueryError, PreparedStatement,
    SessionState,
};

type PlannedBind = (DecodedParameters, Option<Arc<crate::app::BoundReadView>>);

pub(super) async fn validate(
    cassie: Arc<Cassie>,
    session: &CassieSession,
    state: &SessionState,
    prepared: PreparedStatement,
    parameters: DecodedParameters,
) -> Result<PlannedBind, ExtendedQueryError> {
    let Some(parsed) = prepared.parsed.as_deref().cloned() else {
        return Ok((parameters, None));
    };
    let registration = state
        .backend_registration
        .as_ref()
        .ok_or_else(|| ExtendedQueryError::protocol("backend is not registered"))?;
    let cancellation = registration.begin_query();
    let handle = cancellation.handle();
    let session = session.clone();
    let retention = state.portal_memory_controls.clone();
    let describe_key = if session.transaction_catalog_overlay().is_none()
        && session.transaction_catalog_snapshot().is_none()
    {
        state.dml_plan_cache_keys.get(&prepared.id).cloned()
    } else {
        None
    };
    run_pgwire_blocking(cassie, "pgwire_bind_plan", move |cassie| {
        let retained = prepared;
        let owned_parameters = parameters;
        let read = cassie.validate_pgwire_bind_with_prepared_key(
            &session,
            parsed,
            retained.sql_fingerprint,
            &retained.parameter_types,
            &owned_parameters.values,
            (&handle, &retention),
            describe_key.as_ref(),
        )?;
        Ok((owned_parameters, read))
    })
    .await
    .map_err(|error| ExtendedQueryError::cassie(&error))
}
