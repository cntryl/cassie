//! Publishing a transaction overlay: whether COMMIT has anything to write,
//! and the ordered native operations that apply it.

use super::{AdapterTransaction, StorageOverlay};
use crate::adapter::{CassieError, Midge};

#[cfg(test)]
#[path = "publication_tests.rs"]
mod tests;

impl StorageOverlay {
    /// Whether committing this overlay publishes nothing: it stages no row,
    /// range, or sequence restart or rename. A published sequence's `nextval` advances
    /// its owner directly and leaves no change here.
    #[must_use]
    pub fn publishes_nothing(&self) -> bool {
        !self.has_changes() && self.staged_cursor_sequences.is_empty()
    }
}

impl StorageOverlay {
    /// Whether committing this overlay changes, resets or drops a sequence.
    #[must_use]
    pub fn changes_sequences(&self) -> bool {
        let prefix = crate::adapter::key_encoding::sequence_prefix();
        !self.staged_cursor_sequences.is_empty()
            || self.changes.keys().any(|key| key.starts_with(&prefix))
    }

    /// Whether this overlay deletes rows by range, as `TRUNCATE` does.
    #[must_use]
    pub fn deletes_ranges(&self) -> bool {
        !self.ranges.is_empty()
    }

    /// Whether committing this overlay moves the data epoch of its family:
    /// it deletes rows by range, or it rewrote rows when it was staged, as
    /// `ALTER TABLE ... ADD COLUMN ... DEFAULT` does.
    #[must_use]
    pub fn advances_data_epoch(&self) -> bool {
        self.deletes_ranges() || self.changes.contains_key(&Midge::data_epoch_key())
    }

    /// Applies this overlay to the commit transaction: the values its keys
    /// must still have at commit, its range deletions, its writes and
    /// deletions, then the new owners of renamed sequences. The data epoch
    /// counts the writes of every table, so it advances from its committed
    /// value and not from the one that was staged; the caller holds the
    /// family's epoch write lock.
    ///
    /// # Errors
    /// Returns the native error from registering an assertion or staging a
    /// deletion or write.
    pub(crate) fn apply_to_transaction(
        &self,
        tx: &mut AdapterTransaction,
    ) -> Result<(), CassieError> {
        let epoch = Midge::data_epoch_key();
        for (key, change) in self.changes.iter().filter(|(key, _)| **key != epoch) {
            tx.assert_expected_value(key.clone(), &change.expected)
                .map_err(CassieError::from)?;
        }
        for (start, end) in &self.ranges {
            tx.delete_range(start.clone(), end.clone())
                .map_err(CassieError::from)?;
        }
        for (key, change) in self.changes.iter().filter(|(key, _)| **key != epoch) {
            if let Some(value) = &change.value {
                tx.put(key.clone(), value.clone(), change.ttl_seconds)
                    .map_err(CassieError::from)?;
            } else {
                tx.delete(key.clone()).map_err(CassieError::from)?;
            }
        }
        self.apply_sequence_owners(tx)?;
        if self.advances_data_epoch() {
            Midge::increment_data_epoch_in_tx(tx)?;
        }
        Ok(())
    }
}
