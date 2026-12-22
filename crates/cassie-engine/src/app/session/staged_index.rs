//! A transaction's staged rows, as a scan of one index sees them.

use std::sync::Arc;

use cassie_runtime::CassieError;
use cassie_storage::adapter::{StagedIndexRow, StagedIndexRows};

use super::shared_list::SharedList;
use super::staged_keys::KeyedRow;
use super::{SharedCollectionChanges, StagedWriteSnapshot, TransactionRowChange};
use crate::app::unique_rules::KeyDefinition;

/// One version of the staged rows, ordered by the key of one index.
#[derive(Debug)]
pub(crate) struct StagedIndexScan {
    changes: SharedCollectionChanges,
    entries: SharedList<KeyedRow>,
}

impl StagedWriteSnapshot {
    pub(crate) fn index_scan(
        &self,
        definition: &Arc<KeyDefinition>,
    ) -> Result<StagedIndexScan, CassieError> {
        Ok(StagedIndexScan {
            changes: self.shared_changes(),
            entries: self.changes.in_key_order(definition)?,
        })
    }
}

impl StagedIndexRows for StagedIndexScan {
    fn hides(&self, id: &str) -> bool {
        self.changes.contains_key(id)
    }

    fn between<'a>(
        &'a self,
        start: &[u8],
        end: Option<&[u8]>,
        reverse: bool,
    ) -> Box<dyn Iterator<Item = StagedIndexRow<'a>> + 'a> {
        let position = |key: &[u8]| {
            self.entries
                .lower_bound(|entry| entry.key.as_ref().cmp(key))
        };
        let end = end.map_or_else(|| self.entries.end(), position);
        let rows = self
            .entries
            .between(position(start), end)
            .filter_map(|entry| match &entry.row.change {
                TransactionRowChange::Upsert(payload) => Some(StagedIndexRow {
                    key: &entry.key,
                    payload,
                }),
                TransactionRowChange::Delete => None,
            });
        if reverse {
            Box::new(rows.rev())
        } else {
            Box::new(rows)
        }
    }
}
