//! Row ownership for writes that are no row statement: REST document deletes,
//! projection replay, `COPY` into explicit row ids and retention deletes.
//!
//! Such a write behaves like an autocommit statement: it waits for the open
//! transactions that own its rows, and holds a temporary claim until it is done.
//! Without the wait, an owner that commits later writes its older row back.

use std::collections::BTreeSet;
use std::mem::size_of;
use std::time::Instant;

use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;
use uuid::Uuid;

use super::{Cassie, RowKeyClaim, TransactionUniqueWaits};
use crate::midge::adapter::PublicationControlScope;

/// The rows of one write. Dropping it releases them.
pub(crate) struct UnsessionedRowClaim<'a> {
    waits: &'a TransactionUniqueWaits,
    owner: Uuid,
}

impl Drop for UnsessionedRowClaim<'_> {
    fn drop(&mut self) {
        self.waits.release_owner(self.owner);
    }
}

/// The ids of rows to claim, charged to the memory of the request.
pub(crate) struct RowIds {
    ids: BTreeSet<String>,
    _memory: QueryMemoryReservation,
}

impl RowIds {
    pub(super) fn collect<'a>(
        ids: impl Iterator<Item = &'a str>,
        controls: &QueryExecutionControls,
    ) -> Result<Self, CassieError> {
        const SLOT_BYTES: usize = size_of::<String>() + 2 * size_of::<usize>();
        let mut memory = controls.reserve_query_memory(0)?;
        let mut owned = BTreeSet::new();
        for id in ids {
            controls.check_interruption()?;
            memory.try_grow(id.len().saturating_add(SLOT_BYTES))?;
            owned.insert(id.to_owned());
        }
        Ok(Self {
            ids: owned,
            _memory: memory,
        })
    }

    pub(super) const fn ids(&self) -> &BTreeSet<String> {
        &self.ids
    }
}

impl Cassie {
    /// Statements claim rows under the stored name of their table.
    pub(super) fn row_claim_table(&self, collection: &str) -> String {
        let canonical = self.midge.canonical_collection_name(collection);
        self.catalog
            .stored_relation_name(&canonical)
            .unwrap_or(canonical)
    }

    /// A claim that owns no row yet.
    pub(crate) fn unsessioned_row_claim(&self) -> UnsessionedRowClaim<'_> {
        UnsessionedRowClaim {
            waits: &self.transaction_unique_waits,
            owner: Uuid::new_v4(),
        }
    }

    /// Claims the rows for `claim` without waiting. Returns them if another
    /// transaction owns one: nothing is claimed then, and the caller leaves the
    /// write gates and calls [`Self::claim_rows_after_owners`]. While no
    /// transaction owns any row, `ids` is not evaluated.
    ///
    /// The caller holds the write gates. A transaction that claims one of the
    /// rows later needs them before it reads the row again.
    pub(crate) fn blocked_rows<'a>(
        &self,
        claim: &UnsessionedRowClaim<'_>,
        collection: &str,
        ids: impl Iterator<Item = &'a str>,
        controls: &QueryExecutionControls,
    ) -> Result<Option<RowIds>, CassieError> {
        if !claim.waits.has_row_owners() {
            return Ok(None);
        }
        let rows = RowIds::collect(ids, controls)?;
        let table = self.row_claim_table(collection);
        let claimed = claim
            .waits
            .try_claim_row_keys(claim.owner, &table, &rows.ids);
        Ok((!claimed).then_some(rows))
    }

    /// Claims every one of `rows` for `claim` at once, after the transactions
    /// that own one of them have ended. The rows that `claim` had before are
    /// released first, so it owns nothing while it waits and can take no part in
    /// a deadlock.
    ///
    /// The caller must hold no write gate and no catalog lock, because an owner
    /// needs them to commit. The query worker and the catalog reader of the
    /// running statement are given up for the wait. A failed wait ends the write
    /// and drops `claim`, which retires the wait.
    pub(crate) fn claim_rows_after_owners(
        &self,
        claim: &UnsessionedRowClaim<'_>,
        collection: &str,
        rows: &RowIds,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let table = self.row_claim_table(collection);
        claim.waits.release_owner(claim.owner);
        loop {
            controls.check_interruption()?;
            let claimed = claim.waits.claim_row_keys(claim.owner, &table, &rows.ids)?;
            let Some((collection, id, owner, wait_id)) = claimed.into_wait() else {
                return Ok(());
            };
            self.wait_without_statement_resources(controls, || {
                claim
                    .waits
                    .wait_for_row(claim.owner, owner, &collection, &id, wait_id, controls)
            })?;
        }
    }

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
        let table = self.row_claim_table(collection);
        let ids = ids();
        let controls = self.runtime.query_controls(Instant::now());
        let check = || {
            controls.check_interruption()?;
            PublicationControlScope::check_current()
        };
        let claim = self.unsessioned_row_claim();
        loop {
            match waits.claim_row_keys(claim.owner, &table, &ids)? {
                RowKeyClaim::Claimed => return Ok(Some(claim)),
                RowKeyClaim::Wait {
                    collection,
                    id,
                    owner,
                    wait_id,
                } => {
                    // Nothing but claims is held here, so a REST request can
                    // leave its worker to others.
                    self.runtime.wait_without_rest_worker(check, || {
                        waits.wait_for_row_while(
                            claim.owner,
                            owner,
                            &collection,
                            &id,
                            wait_id,
                            check,
                        )
                    })?;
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
