//! Versions of the rows a statement snapshot reads from chosen tables.

use super::NativeStatementSnapshot;

impl NativeStatementSnapshot {
    /// A version of the heap rows this snapshot reads from `relations`, by
    /// storage relation id, or `None` when it cannot be known.
    ///
    /// Two snapshots of one open database that report the same version for the
    /// same relations read the same rows from them, whatever else was written
    /// in between. Versions are neither persistent nor comparable between
    /// databases, and cover rows alone: not metadata, column-store rows,
    /// search indexes or maintained outputs.
    #[must_use]
    pub fn table_version(&self, relations: &[u64]) -> Option<u64> {
        let (epochs, epoch) = self.tx.heap_snapshot()?;
        epochs.last_change(relations, epoch)
    }
}

#[cfg(test)]
#[path = "table_versions_tests.rs"]
mod tests;
