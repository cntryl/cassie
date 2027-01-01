//! Tables whose rows a pending schema change read (#2783).
//!
//! An index entry or a checked constraint holds only for the rows that the
//! statement read. A later write of another session may leave no trace in the
//! catalog, so COMMIT compares the write generation of the table itself.

use super::StorageOverlay;

/// What the last committed write of a table was before its rows were read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowRead {
    pub storage_id: u64,
    pub generation: u64,
    pub truncation_mark: u64,
}

impl StorageOverlay {
    /// Records `read` for the table that other sessions know as `collection`.
    /// The first read of a transaction counts, as later ones may see more.
    pub fn record_row_read(&mut self, collection: &str, read: RowRead) {
        self.row_reads.entry(collection.to_owned()).or_insert(read);
    }

    pub fn row_reads(&self) -> impl Iterator<Item = (&str, RowRead)> {
        self.row_reads
            .iter()
            .map(|(collection, read)| (collection.as_str(), *read))
    }

    /// Records a materialized view that this transaction creates. Its creation
    /// time stays when the view is renamed.
    pub fn record_built_view(&mut self, created_ms: u64, truncation_mark: u64) {
        self.built_views
            .entry(created_ms)
            .or_insert(truncation_mark);
    }
}
