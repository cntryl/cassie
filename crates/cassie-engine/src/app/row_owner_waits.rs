//! Row ownership for writes outside a SQL statement, which are REST document
//! deletes and projection replay.
//!
//! Such a write behaves like an autocommit statement: it waits for the open
//! transactions that own its rows, and holds a temporary claim until it is done.
//! Without the wait, an owner that commits later writes its older row back.

use std::collections::BTreeSet;
use std::time::Instant;

use cassie_runtime::CassieError;
use uuid::Uuid;

use super::{Cassie, RowKeyClaim, TransactionUniqueWaits};
use crate::midge::adapter::PublicationControlScope;

/// The rows of one write. Dropping it releases them.
pub(super) struct UnsessionedRowClaim<'a> {
    waits: &'a TransactionUniqueWaits,
    owner: Uuid,
}

impl Drop for UnsessionedRowClaim<'_> {
    fn drop(&mut self) {
        self.waits.release_owner(self.owner);
    }
}

impl Cassie {
    /// Claims every row in `ids` at once, after the transactions that own one of
    /// them have ended. Returns `None` without evaluating `ids` while no
    /// transaction owns any row; see [`Self::needs_row_claim`].
    ///
    /// The caller must hold no write gate and no projection publication, because
    /// an owner needs the gates to commit. The wait ends with an error at the
    /// query timeout, or when the ambient request is canceled.
    pub(super) fn claim_unsessioned_rows(
        &self,
        collection: &str,
        ids: impl FnOnce() -> BTreeSet<String>,
    ) -> Result<Option<UnsessionedRowClaim<'_>>, CassieError> {
        let waits: &TransactionUniqueWaits = &self.transaction_unique_waits;
        if !waits.has_row_owners() {
            return Ok(None);
        }
        // Statements claim rows under the stored name of the table.
        let canonical = self.midge.canonical_collection_name(collection);
        let table = self
            .catalog
            .stored_relation_name(&canonical)
            .unwrap_or(canonical);
        let ids = ids();
        let controls = self.runtime.query_controls(Instant::now());
        let check = || {
            controls.check_interruption()?;
            PublicationControlScope::check_current()
        };
        let claim = UnsessionedRowClaim {
            waits,
            owner: Uuid::new_v4(),
        };
        loop {
            match waits.claim_row_keys(claim.owner, &table, &ids)? {
                RowKeyClaim::Claimed => return Ok(Some(claim)),
                RowKeyClaim::Wait {
                    collection,
                    id,
                    owner,
                    wait_id,
                } => {
                    waits.wait_for_row_while(
                        claim.owner,
                        owner,
                        &collection,
                        &id,
                        wait_id,
                        check,
                    )?;
                }
            }
        }
    }

    /// Whether a transaction claimed a row after [`Self::claim_unsessioned_rows`]
    /// returned no claim. Checked under the write gates; the write then releases
    /// them and claims its rows.
    pub(super) fn needs_row_claim(&self, claim: Option<&UnsessionedRowClaim<'_>>) -> bool {
        claim.is_none() && self.transaction_unique_waits.has_row_owners()
    }
}
