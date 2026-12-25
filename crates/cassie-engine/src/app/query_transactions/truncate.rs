//! COMMIT's check that no write landed on a table after this transaction
//! truncated it (#1921).
//!
//! Cassie has no cross-statement table lock, so another session can commit
//! rows into a table while this transaction's `TRUNCATE` is pending. The
//! pending range deletion would remove those acknowledged rows. Instead,
//! COMMIT takes the truncated tables' write gates with its other gates and
//! returns `40001` when any truncated table's write generation moved.

use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;
use cassie_storage::adapter::StorageOverlay;

pub(super) struct TruncateFence {
    generations: Vec<(String, u64)>,
}

impl TruncateFence {
    pub(super) fn capture(overlay: &StorageOverlay) -> Self {
        Self {
            generations: overlay
                .truncate_generations()
                .map(|(collection, generation)| (collection.to_owned(), generation))
                .collect(),
        }
    }

    /// The commit's row gates plus the truncated tables' gates, so writers to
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
            .collect()
    }

    /// Fails with `40001` when a truncated table was written after the
    /// truncate observed it. Callers hold the gates from
    /// [`Self::gate_collections`].
    pub(super) fn validate(
        &self,
        midge: &cassie_storage::adapter::Midge,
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
        }
        Ok(())
    }
}
