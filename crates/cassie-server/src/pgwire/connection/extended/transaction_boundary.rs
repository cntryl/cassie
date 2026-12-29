//! Operation admission before portal execution and its fast paths.

use super::{Cassie, CassieSession, ExtendedQueryError, RuntimeState, SessionState};
use crate::sql::ast::{ParsedStatement, StatementFamily};

pub(super) fn prepare_execute(
    state: &mut SessionState,
    session: &CassieSession,
    portal_name: &str,
    max_rows: i32,
) -> Result<(usize, bool), ExtendedQueryError> {
    let max_rows = usize::try_from(max_rows.max(0))
        .map_err(|_| ExtendedQueryError::protocol("invalid execute row limit"))?;
    let first = state
        .extended_cycle
        .start_execute()
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    if let Some(parsed) = state
        .portals
        .get(portal_name)
        .and_then(|portal| state.statement_for_portal(portal))
        .and_then(|prepared| prepared.parsed.as_ref())
    {
        Cassie::ensure_transaction_recovery(session, parsed)
            .map_err(|error| ExtendedQueryError::cassie(&error))?;
    }
    Ok((max_rows, first))
}

pub(super) async fn admit_statement(
    cassie: std::sync::Arc<Cassie>,
    state: &mut SessionState,
    session: &CassieSession,
    parsed: &ParsedStatement,
    catalog: &crate::catalog::Catalog,
    first_execute: bool,
) -> Result<bool, ExtendedQueryError> {
    let standalone = parsed.statement.family() != StatementFamily::Runtime;
    if standalone {
        if !first_execute {
            return Err(ExtendedQueryError::unsupported(
                "standalone DDL must be the first Execute after Sync",
            ));
        }
        state.extended_cycle = super::super::transactions::ExtendedCycle::StandaloneComplete;
    }
    if !session.is_transaction_active()
        && !session.is_transaction_failed()
        && super::super::transactions::eligible(parsed, catalog, true)
    {
        begin_implicit(cassie, session)
            .await
            .map_err(|error| ExtendedQueryError::cassie(&error))?;
    }
    Ok(standalone)
}

async fn begin_implicit(
    cassie: std::sync::Arc<Cassie>,
    session: &CassieSession,
) -> Result<(), cassie_runtime::CassieError> {
    let begin = |session: &CassieSession| {
        session.begin_implicit_transaction_for_operation(session.operation_failure_authority())
    };
    if session.transaction_is_uncontended() {
        return begin(session);
    }
    let session = session.clone();
    super::run_pgwire_blocking(cassie, "pgwire_implicit_begin", move |_| begin(&session)).await
}

/// The owner before Execute, independent from the replacement block's status.
pub(super) struct TransactionOwner {
    active: bool,
    generation: u64,
}

impl TransactionOwner {
    pub(super) fn capture(session: &CassieSession) -> Self {
        Self {
            active: session.is_transaction_active() || session.is_transaction_failed(),
            generation: session.transaction_generation(),
        }
    }

    pub(super) fn close_completed(
        self,
        state: &mut SessionState,
        runtime: &RuntimeState,
        session: &CassieSession,
    ) {
        let _ = (self.active, self.generation);
        super::super::transactions::clear_owned_idle_portals(runtime, state, session);
    }
}
