//! The rows that a statement's referential actions change belong to its
//! transaction, as the rows that the statement matched do (#2026). They are
//! claimed once the statement knows them, before it publishes. A row that
//! another transaction owns ends the attempt: the statement waits without the
//! write gates and runs again on what that transaction left.

use super::{
    Cassie, CassieSession, FunctionMeta, HashMap, QueryError, RowClaim, RowMutation, RowWaitContext,
};
use crate::app::StatementMutationBatch;
use cassie_runtime::controls::QueryExecutionControls;
use std::sync::Arc;
use uuid::Uuid;

/// What one statement needs to claim the rows that its actions change.
pub(super) struct CascadeClaims<'a> {
    mutation: RowMutation<'a>,
    functions: &'a HashMap<String, FunctionMeta>,
    /// The owner of an autocommit statement's claims, once there is one.
    owner: Option<StatementOwner>,
}

/// Who holds the claims of an autocommit statement.
enum StatementOwner {
    /// The owner of the rows that the statement matched, so that a wait cycle
    /// through them is found.
    MatchedRows(Uuid),
    /// An owner made for the actions alone. Dropping the claim releases it.
    Actions(RowClaim),
}

impl StatementOwner {
    const fn id(&self) -> Uuid {
        match self {
            Self::MatchedRows(owner) => *owner,
            Self::Actions(claim) => claim.owner(),
        }
    }
}

/// A row that an action changes and another transaction owns.
pub(super) struct CascadedRow {
    owner: Uuid,
    blocker: Uuid,
    wait_id: Uuid,
    table: String,
    id: String,
}

impl<'a> CascadeClaims<'a> {
    pub(super) fn new(
        mutation: RowMutation<'a>,
        functions: &'a HashMap<String, FunctionMeta>,
        owner: Option<Uuid>,
    ) -> Self {
        Self {
            mutation,
            functions,
            owner: owner.map(StatementOwner::MatchedRows),
        }
    }

    /// Claims the rows that the actions of `batch` changed, or returns one that
    /// another transaction owns. The caller holds the write gates.
    pub(super) fn claim(
        &mut self,
        cassie: &Cassie,
        original: &CassieSession,
        controls: &QueryExecutionControls,
        batch: &StatementMutationBatch,
    ) -> Result<Option<CascadedRow>, QueryError> {
        let rows = batch.session().take_cascaded_rows();
        if rows.is_empty() {
            return Ok(None);
        }
        let waits = &cassie.transaction_unique_waits;
        let owner = if batch.has_enclosing_transaction() {
            batch.unique_owner_id()
        } else if waits.has_row_owners() {
            self.statement_owner(cassie)
        } else {
            // No transaction holds a row, and none can write one before this
            // statement leaves the write gates.
            return Ok(None);
        };
        let claim = original.with_row_admission_owner(None, controls, |_| {
            waits.claim_rows_of_tables(owner, &rows)
        })?;
        let Some((folded, id, blocker, wait_id)) = claim.into_wait() else {
            return Ok(None);
        };
        // Claims fold the table name; the catalog knows the stored one.
        let table = rows
            .into_keys()
            .find(|name| name.eq_ignore_ascii_case(&folded))
            .unwrap_or(folded);
        Ok(Some(CascadedRow {
            owner,
            blocker,
            wait_id,
            table,
            id,
        }))
    }

    fn statement_owner(&mut self, cassie: &Cassie) -> Uuid {
        self.owner
            .get_or_insert_with(|| {
                StatementOwner::Actions(RowClaim::new(
                    Arc::clone(&cassie.transaction_unique_waits),
                    Uuid::new_v4(),
                ))
            })
            .id()
    }

    /// Waits for the owner of `row` without the write gates, which the owner
    /// needs to commit. A REPEATABLE READ statement fails when the owner
    /// committed a change of the row.
    pub(super) fn wait(
        &self,
        cassie: &Cassie,
        session: &CassieSession,
        controls: &QueryExecutionControls,
        row: &CascadedRow,
    ) -> Result<(), QueryError> {
        let context = RowWaitContext {
            cassie,
            session,
            mutation: self.mutation,
            functions: self.functions,
            admission_owner: session.with_row_admission_owner(None, controls, Ok)?,
        };
        let waits = &cassie.transaction_unique_waits;
        let waited = context.wait(controls, |controls| {
            waits.wait_for_row(
                row.owner,
                row.blocker,
                &row.table,
                &row.id,
                row.wait_id,
                controls,
            )
        });
        if let Err(error) = waited {
            waits.abandon_row_wait(row.owner, row.blocker, row.wait_id);
            return Err(error.into());
        }
        if session.is_repeatable_read_write() {
            cassie.check_repeatable_conflict_row(session, &row.table, &row.id, controls)?;
        }
        Ok(())
    }
}
