//! Publishing a transaction overlay: whether COMMIT has anything to write,
//! and the ordered native operations that apply it.

use super::{AdapterTransaction, StorageOverlay};
use crate::adapter::{CassieError, Midge};

#[cfg(test)]
#[path = "publication_tests.rs"]
mod tests;

impl StorageOverlay {
    /// Whether committing this overlay publishes nothing: it stages no row,
    /// range, or sequence restart. A published sequence's `nextval` advances
    /// its owner directly and leaves no change here.
    #[must_use]
    pub fn publishes_nothing(&self) -> bool {
        !self.has_changes() && self.restarted_sequences.is_empty()
    }
}

impl StorageOverlay {
    /// Whether this overlay deletes rows by range, as `TRUNCATE` does.
    #[must_use]
    pub fn deletes_ranges(&self) -> bool {
        !self.ranges.is_empty()
    }

    /// Applies this overlay to the commit transaction: its range deletions,
    /// the preimage assertions Midge validates against committed state at
    /// commit, then its writes and deletions. Rows deleted by range advance
    /// the data epoch as rows deleted by key do; the caller holds the
    /// family's epoch write lock.
    ///
    /// # Errors
    /// Returns the native error from registering an assertion or staging a
    /// deletion or write.
    pub(crate) fn apply_to_transaction(
        &self,
        tx: &mut AdapterTransaction,
    ) -> Result<(), CassieError> {
        for (start, end) in &self.ranges {
            tx.delete_range(start.clone(), end.clone())
                .map_err(CassieError::from)?;
        }
        for (key, change) in &self.changes {
            tx.assert_expected_value(key.clone(), &change.expected)
                .map_err(CassieError::from)?;
        }
        for (key, change) in &self.changes {
            if let Some(value) = &change.value {
                tx.put(key.clone(), value.clone(), change.ttl_seconds)
                    .map_err(CassieError::from)?;
            } else {
                tx.delete(key.clone()).map_err(CassieError::from)?;
            }
        }
        if self.deletes_ranges() {
            Midge::increment_data_epoch_in_tx(tx)?;
        }
        Ok(())
    }
}
