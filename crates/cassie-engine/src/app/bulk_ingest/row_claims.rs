//! Row ownership of a `COPY` with explicit row ids, which replaces stored rows.

use std::sync::Arc;

use super::{Cassie, CassieError, CassieSession, CopyColumn, CopyStatement};
use crate::app::{RowIds, UnsessionedRowClaim};
use cassie_runtime::controls::QueryExecutionControls;

impl Cassie {
    /// Claims the rows that `rows` replaces, after the transactions that own one
    /// of them have ended. A transaction keeps its claims until it ends. An
    /// autocommit `COPY` puts them into `claim`, and has nothing to claim while
    /// no transaction owns a row.
    ///
    /// The caller must hold no write gate and no catalog lock, because an owner
    /// needs them to commit.
    pub(super) fn claim_copy_rows<'a>(
        &'a self,
        session: &CassieSession,
        statement: &CopyStatement,
        rows: &[Vec<Option<String>>],
        claim: &mut Option<UnsessionedRowClaim<'a>>,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let transactional = session.is_transaction_active();
        let needed = if transactional {
            // No other session can reach a table that is not published yet.
            self.publication_catalog
                .collection_storage_id(&statement.table)
                .is_some()
        } else {
            self.transaction_unique_waits.has_row_owners()
        };
        if !needed {
            return Ok(());
        }
        let columns = self.copy_target_columns(statement)?;
        let Some(position) = columns.iter().position(is_row_id) else {
            return Ok(());
        };
        let ids = rows
            .iter()
            .filter_map(|row| row.get(position).and_then(Option::as_deref));
        let ids = RowIds::collect(ids, controls)?;
        if transactional {
            return self.claim_transaction_rows(session, &statement.table, &ids, controls);
        }
        let claim = claim.get_or_insert_with(|| self.unsessioned_row_claim());
        self.claim_rows_after_owners(claim, &statement.table, &ids, controls)
    }

    /// Whether a transaction claimed a row after an autocommit `COPY` found
    /// nothing to claim. Checked under the write gates; the `COPY` then releases
    /// them and claims its rows.
    pub(super) fn needs_copy_claim(
        &self,
        session: &CassieSession,
        columns: &[CopyColumn],
        claim: Option<&UnsessionedRowClaim<'_>>,
    ) -> bool {
        columns.iter().any(is_row_id)
            && !session.is_transaction_active()
            && self.needs_row_claim(claim)
    }

    /// A REPEATABLE READ transaction fails when the owner that it waited for
    /// committed a change of the row.
    fn claim_transaction_rows(
        &self,
        session: &CassieSession,
        collection: &str,
        rows: &RowIds,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        session.attach_transaction_unique_waits(Arc::clone(&self.transaction_unique_waits));
        let waits = &self.transaction_unique_waits;
        let table = self.row_claim_table(collection);
        let transaction = session.with_row_admission_owner(None, controls, Ok)?;
        let owner = session.transaction_unique_owner_id();
        loop {
            // The session lock keeps the transaction from ending in between.
            let claimed = session.with_row_admission_owner(Some(transaction), controls, |_| {
                waits.claim_row_keys(owner, &table, rows.ids())
            })?;
            let Some((collection, id, blocker, wait_id)) = claimed.into_wait() else {
                return Ok(());
            };
            self.wait_without_statement_resources(controls, || {
                session.wait_for_lock(controls, |bounded| {
                    waits.wait_for_row(owner, blocker, &collection, &id, wait_id, bounded)
                })
            })
            .inspect_err(|_| waits.abandon_row_wait(owner, blocker, wait_id))?;
            if session.is_repeatable_read_write() {
                self.check_repeatable_conflict_row(session, &table, &id, controls)?;
            }
        }
    }
}

const fn is_row_id(column: &CopyColumn) -> bool {
    matches!(column, CopyColumn::RowId)
}
