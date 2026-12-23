//! The order in which committed `TRUNCATE`s emptied tables (#2011).
//!
//! `TRUNCATE` keeps a table's identity and layout, so the catalog does not show
//! an open transaction that the rows it read are gone. The log lives in memory:
//! no transaction outlives the process that keeps it.

use std::collections::HashMap;

use parking_lot::Mutex;

use super::{Midge, StorageOverlay};

#[derive(Default)]
pub(super) struct TruncationLog(Mutex<Truncations>);

#[derive(Default)]
struct Truncations {
    committed: u64,
    /// The last truncation of each table, by the table's storage identity.
    latest: HashMap<u64, u64>,
}

impl Midge {
    /// Logs the tables that the committed `overlay` truncated. The caller
    /// still holds their write gates.
    pub fn record_truncations(&self, overlay: &StorageOverlay) {
        let mut truncated = overlay.truncated_relations().peekable();
        if truncated.peek().is_none() {
            return;
        }
        let mut log = self.truncation_log.0.lock();
        log.committed += 1;
        let truncation = log.committed;
        log.latest
            .extend(truncated.map(|storage_id| (storage_id, truncation)));
    }

    /// Marks the truncations committed so far. A reader that takes the mark
    /// before it reads asks [`Self::truncated_since`] whether its rows are gone.
    #[must_use]
    pub fn truncation_mark(&self) -> u64 {
        self.truncation_log.0.lock().committed
    }

    /// Whether the table with `storage_id` was truncated after `mark`.
    #[must_use]
    pub fn truncated_since(&self, storage_id: u64, mark: u64) -> bool {
        self.truncation_log
            .0
            .lock()
            .latest
            .get(&storage_id)
            .is_some_and(|latest| *latest > mark)
    }
}
