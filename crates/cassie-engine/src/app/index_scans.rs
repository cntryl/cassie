//! Scans of a scalar index as one session sees the table.
//!
//! A transaction's own changes are not in the index before it commits. These
//! scans merge them in, so a statement can use an index whether or not its
//! transaction has already written to the table.

use cassie_core::request::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::{
    QueryStorageRequest, ScalarIndexScanHit, ScalarIndexScanRequest, StagedIndexRows,
};

use super::{Cassie, CassieSession, StagedIndexScan, StatementReadControls};
use crate::catalog::{collections::CollectionStorageMode, IndexMeta};

impl Cassie {
    /// About how many rows of `collection` the session sees, when that is
    /// known without reading the table.
    pub(crate) fn approximate_row_count(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
    ) -> Option<u64> {
        let stored = self.catalog.read_cardinality_stats(|statistics| {
            let known = statistics.get(collection).or_else(|| {
                statistics
                    .iter()
                    .find(|(stored, _)| crate::catalog::name_matches(stored, collection))
                    .map(|(_, known)| known)
            })?;
            known.hydrated.then_some(known.row_count)
        })?;
        let staged = session.map_or(0, |session| {
            session
                .staged_write_snapshot(collection)
                .ordered_changes()
                .len()
        });
        Some(stored.saturating_add(u64::try_from(staged).unwrap_or(u64::MAX)))
    }

    /// Whether index scans of `collection` can answer for `session`. Once the
    /// session has staged rows, the stored entries, the rows they name and the
    /// staged rows all have to come from the view of one statement.
    pub(crate) fn index_scans_see_staged_rows(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        controls: &QueryExecutionControls,
    ) -> bool {
        session.is_none_or(|session| !session.has_collection_changes(collection))
            || self.catalog.collection_storage_mode(collection)
                == Some(CollectionStorageMode::RowStore)
                && self.reads_one_statement_view(session, collection, controls)
    }

    /// Whether `controls` pin the statement's view of `collection`, including
    /// what `session` had staged when the statement began.
    pub(crate) fn reads_one_statement_view(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        controls: &QueryExecutionControls,
    ) -> bool {
        // Legacy unqualified collections are stored in the instance's default
        // database, even when the requesting session has a database of its own.
        let database = crate::catalog::relation_database_name(collection);
        let database = database.as_deref().unwrap_or(&self.default_database);
        controls.statement_read().is_some_and(|owner| {
            owner.matches(&self.midge, database)
                && session.is_none_or(|session| {
                    owner
                        .overlay()
                        .is_some_and(|overlay| overlay.matches_session(session))
                })
        })
    }

    /// The hits of `request` among the stored rows of `collection` and the
    /// ones that `session` has staged.
    pub(crate) fn scan_index(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        controls: &QueryExecutionControls,
    ) -> Result<AccountedVec<ScalarIndexScanHit>, CassieError> {
        let staged = self.staged_index_scan(session, collection, index)?;
        Ok(self.midge.scan_scalar_index_with_staged(
            index,
            request,
            staged.as_ref().map(|staged| staged as &dyn StagedIndexRows),
            &controls.storage_request(),
        )?)
    }

    /// The rows of `collection` that `session` has staged, in the order of
    /// `index`. `None` when there are none.
    pub(crate) fn staged_index_scan(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        index: &IndexMeta,
    ) -> Result<Option<StagedIndexScan>, CassieError> {
        session
            .map(|session| session.staged_write_snapshot(collection))
            .filter(|staged| !staged.is_empty())
            .map(|staged| staged.index_scan(&self.index_key_definition(collection, index)?))
            .transpose()
    }
}
