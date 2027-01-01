//! COMMIT's check that no write landed on a table after this transaction
//! truncated it (#1921), or after a schema change read its rows (#2783).
//!
//! Cassie has no cross-statement table lock, so another session can commit
//! rows into a table while this transaction's `TRUNCATE` is pending. The
//! pending range deletion would remove those acknowledged rows. Instead,
//! COMMIT takes the truncated tables' write gates with its other gates and
//! returns `40001` when any truncated table's write generation moved. The same
//! holds for an index or a constraint that was built from the rows of a table.

use super::Cassie;
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;
use cassie_storage::adapter::{RowRead, StorageOverlay};

pub(super) struct TruncateFence {
    generations: Vec<(String, u64)>,
    row_reads: Vec<(String, RowRead)>,
}

impl TruncateFence {
    pub(super) fn capture(overlay: &StorageOverlay) -> Self {
        Self {
            generations: overlay
                .truncate_generations()
                .map(|(collection, generation)| (collection.to_owned(), generation))
                .collect(),
            row_reads: overlay
                .row_reads()
                .map(|(collection, read)| (collection.to_owned(), read))
                .collect(),
        }
    }

    /// The commit's row gates plus the gates of the truncated and read tables, so writers to
    /// those tables cannot commit between validation and publication.
    pub(super) fn gate_collections(&self, collections: &[String]) -> Vec<String> {
        collections
            .iter()
            .cloned()
            .chain(
                self.generations
                    .iter()
                    .map(|(collection, _)| collection.clone()),
            )
            .chain(
                self.row_reads
                    .iter()
                    .map(|(collection, _)| collection.clone()),
            )
            .collect()
    }

    /// Fails with `40001` when a truncated or read table was written after the
    /// transaction observed it. Callers hold the gates from
    /// [`Self::gate_collections`].
    pub(super) fn validate_and_rebase(
        &self,
        midge: &cassie_storage::adapter::Midge,
        overlay: &mut StorageOverlay,
    ) -> Result<(), CassieError> {
        for (collection, observed) in &self.generations {
            if midge.committed_collection_generation(collection)? != *observed {
                return Err(CassieError::Transaction {
                    kind: TransactionErrorKind::SerializationFailure,
                    message: format!(
                        "could not serialize access due to concurrent update of \"{}\" \
                         after TRUNCATE",
                        crate::catalog::local_name(collection)
                    ),
                });
            }
            midge.rebase_truncate_projection_state_reset(overlay, collection)?;
        }
        for (collection, read) in &self.row_reads {
            if midge.committed_collection_generation(collection)? != read.generation
                || midge.truncated_since(read.storage_id, read.truncation_mark)
            {
                return Err(CassieError::Transaction {
                    kind: TransactionErrorKind::SerializationFailure,
                    message: format!(
                        "could not serialize access due to concurrent update of \"{}\" \
                         after a schema change read its rows",
                        crate::catalog::local_name(collection)
                    ),
                });
            }
        }
        Ok(())
    }

    pub(super) fn refresh_catalog(cassie: &Cassie, database: &str, overlay: &StorageOverlay) {
        for id in overlay.truncated_relations() {
            if let Some(collection) = cassie
                .publication_catalog
                .collection_name_by_storage_id_in_database(id, database, &cassie.default_database)
            {
                cassie.refresh_committed_truncate_projection_metadata(&collection);
            }
        }
    }
}

impl Cassie {
    /// Retires the planner hint and publishes reset hash counts while the
    /// acknowledged truncate still owns its collection gate.
    pub(crate) fn refresh_committed_truncate_projection_metadata(&self, collection: &str) {
        let _fresh = crate::app::StatementReadScope::enter(None);
        let collection = self.midge.canonical_collection_name(collection);
        self.publication_catalog
            .clear_cardinality_stats(&collection);
        match self.midge.projection_metadata(&collection) {
            Ok(Some(metadata)) => self
                .publication_catalog
                .refresh_collection_projection_metadata(metadata),
            Ok(None) => {}
            Err(error) => {
                self.publication_catalog
                    .mark_collection_projection_hashes_incomplete(&collection);
                tracing::warn!(%error, collection, "Could not refresh truncated projection metadata");
            }
        }
    }
}
