//! Ordinary prepared execution and its optional sorted portal output.

use super::super::statement_trace::{self, ExecuteTrace};
use super::portal_state::{write_fresh_result, FreshPortalWriteRequest};
use super::{
    sorted_portal, transaction_boundary, Arc, AsyncWrite, Cassie, CassieSession,
    ExtendedQueryError, PortalExecution, PreparedStatement, RuntimeState, SessionState,
};
use crate::runtime::PgwireQueryCancellationGuard;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use std::time::{Duration, Instant};

pub(super) struct PreparedPortalRequest<'a> {
    pub(super) portal_name: &'a str,
    pub(super) portal: &'a PortalExecution,
    pub(super) prepared: &'a PreparedStatement,
    pub(super) parsed: &'a Arc<crate::sql::ast::ParsedStatement>,
    pub(super) max_rows: usize,
    pub(super) standalone: bool,
}

struct PreparedPortalExecution {
    cancellation_handle: QueryCancellationHandle,
    cancellation: Option<PgwireQueryCancellationGuard>,
    result_cap: usize,
    explicit_commit: bool,
    transaction_owner: transaction_boundary::TransactionOwner,
    output: sorted_portal::Output,
    controls: QueryExecutionControls,
    worker: Option<Duration>,
}

pub(super) async fn execute_prepared_portal(
    cassie: Arc<Cassie>,
    runtime: &RuntimeState,
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    session: &CassieSession,
    request: PreparedPortalRequest<'_>,
    observation: Option<ExecuteTrace<'_>>,
) -> Result<(), ExtendedQueryError> {
    let select = matches!(
        &request.parsed.statement,
        crate::sql::ast::QueryStatement::Select(_)
    );
    let notice =
        super::super::simple_execution::statement_notice(&cassie, session, request.parsed, true);
    let PreparedPortalRequest {
        portal_name,
        portal,
        prepared,
        max_rows,
        standalone,
        ..
    } = request;
    let PreparedPortalExecution {
        cancellation_handle,
        mut cancellation,
        result_cap,
        explicit_commit,
        transaction_owner,
        output,
        controls,
        worker,
    } = run_prepared_portal(&cassie, state, session, request, observation.as_ref()).await?;
    #[cfg(feature = "replay-benchmark-observation")]
    super::super::wire_cycle::worker_returned(&mut state.wire_cycle);
    let result = match output {
        sorted_portal::Output::Fitted(result) => {
            session.statement_completed(result.affected_rows());
            result
        }
        sorted_portal::Output::Spilled(owner) => {
            transaction_owner.close_completed(state, runtime, session);
            return sorted_portal::write_execute(
                cassie,
                write_half,
                sorted_portal::Request {
                    state,
                    session,
                    portal,
                    max_rows,
                },
                *owner,
                &cancellation_handle,
                &controls,
            )
            .await;
        }
    };
    let rows = (select && max_rows == 0 && observation.is_some()).then(|| result.row_count());
    let standalone_publication = standalone && session.is_implicit_transaction();
    let controls = if standalone_publication {
        commit_standalone_portal_transaction(cassie, session, controls).await?;
        None
    } else {
        Some(controls)
    };
    let publication_complete = explicit_commit || (standalone && !session.is_transaction_active());
    if publication_complete {
        drop(cancellation.take());
    }
    transaction_owner.close_completed(state, runtime, session);
    if let Some(notice) = notice {
        super::super::writers::write_wire_notice(write_half, &notice)
            .await
            .map_err(|error| ExtendedQueryError::write_failed(&error))?;
    }
    let acknowledgement_cancellation = cancellation
        .as_ref()
        .map(PgwireQueryCancellationGuard::handle);

    write_fresh_result(
        write_half,
        FreshPortalWriteRequest {
            state,
            portal_name,
            portal,
            prepared,
            result,
            cancellation: acknowledgement_cancellation,
            max_rows,
            result_cap,
        },
    )
    .await?;
    #[cfg(feature = "replay-benchmark-observation")]
    super::super::wire_cycle::delivery_returned(&mut state.wire_cycle);
    if let Some(observation) = observation {
        observation.record_fitted(worker, controls.as_ref().zip(rows));
    }
    if standalone && state.remove_portal(portal_name).is_some() {
        runtime.record_pgwire_portal_delta(-1);
    }
    Ok(())
}

async fn run_prepared_portal(
    cassie: &Arc<Cassie>,
    state: &SessionState,
    session: &CassieSession,
    request: PreparedPortalRequest<'_>,
    observation: Option<&ExecuteTrace<'_>>,
) -> Result<PreparedPortalExecution, ExtendedQueryError> {
    let PreparedPortalRequest {
        portal_name,
        portal,
        prepared,
        parsed,
        max_rows,
        ..
    } = request;
    let execution_session = session.clone();
    let execution_prepared = prepared.clone();
    let params = portal.params.clone();
    let registration = state
        .backend_registration
        .as_ref()
        .ok_or_else(|| ExtendedQueryError::protocol("backend is not registered"))?;
    let cancellation_guard = registration.begin_query();
    let cancellation_handle = cancellation_guard.handle();
    let cancellation = Some(cancellation_guard);
    let admission = super::super::blocking::prepare_pgwire_worker(
        cassie,
        session,
        &parsed.statement,
        &cancellation_handle,
    )
    .await
    .map_err(|error| ExtendedQueryError::cassie(&error))?;
    let observation = observation.filter(|_| max_rows == 0);
    let observe_slow = observation.is_some_and(|observation| observation.slow.is_some());
    if let Some(observation) = observation {
        statement_trace::observe_scan(
            observation.span,
            &parsed.statement,
            admission.as_ref(),
            observe_slow,
        );
    }
    session.note_operation_worker_started();
    let result_cap = cassie.runtime().limits().max_result_rows;
    let explicit_commit = matches!(
        &parsed.statement,
        crate::sql::ast::QueryStatement::Transaction(transaction)
            if matches!(
                &transaction.action,
                crate::sql::ast::TransactionAction::Commit
            )
    );
    let transaction_owner = transaction_boundary::TransactionOwner::capture(session);
    let bound_read = state.portal_reads.get(portal_name);
    let offer = sorted_portal::offer(cassie, state, session, portal, max_rows, parsed);
    let parsed = Arc::clone(parsed);
    let worker_cancel = cancellation_handle.clone();
    let (output, (controls, worker)) = sorted_portal::run_prepared(
        cassie,
        "pgwire_extended_query",
        offer,
        &cancellation_handle,
        move |cassie, offer| {
            let _bound = crate::app::BoundReadScope::enter(bound_read);
            let prepared = execution_prepared;
            let parsed = parsed.as_ref().clone();
            let start = observe_slow.then(Instant::now);
            let (result, controls) = cassie.execute_admitted_portal_retaining_controls(
                &execution_session,
                (parsed, &prepared.query),
                prepared.sql_fingerprint,
                (params, &prepared.parameter_types),
                (ExecutionMode::ExtendedQuery, offer),
                (&worker_cancel, admission),
            )?;
            Ok((result, (controls, start.map(|start| start.elapsed()))))
        },
    )
    .await
    .map_err(|error| ExtendedQueryError::cassie(&error))?;
    Ok(PreparedPortalExecution {
        cancellation_handle,
        cancellation,
        result_cap,
        explicit_commit,
        transaction_owner,
        output,
        controls,
        worker,
    })
}

async fn commit_standalone_portal_transaction(
    cassie: Arc<Cassie>,
    session: &CassieSession,
    controls: QueryExecutionControls,
) -> Result<(), ExtendedQueryError> {
    if let Err(error) = super::super::transactions::commit_implicit_query(
        cassie,
        session,
        "pgwire_standalone_ddl_commit",
        controls,
    )
    .await
    {
        super::super::transactions::fail_owned_transaction(session).await;
        return Err(ExtendedQueryError::cassie(&error));
    }
    Ok(())
}
