//! Index scans of a transaction that has changed rows of the scanned table.
//!
//! The changed rows have no entries in the index until the transaction commits.
//! A scan derives those entries and merges them with the stored ones in key
//! order, so it answers as if they were already there.

use cassie_core::types::packed_document::PackedDocument;
use std::cmp::Ordering;
use std::iter::Peekable;

use super::codec::encode_covering_fields;
use super::scan::{check_controls, decode_scalar_index_id, ScanKeys};
use super::{scalar_index_canonical_payload, CassieError, Midge, ScalarIndexScanRequest};
use crate::adapter::{AdapterTransaction, StorageRequestContext};
use crate::catalog::IndexMeta;
use crate::row_blob::RowSchema;

#[cfg(test)]
#[path = "staged_tests.rs"]
mod tests;

/// The rows a transaction has changed in the table of a scanned index.
pub trait StagedIndexRows {
    /// Whether the transaction has replaced or deleted the stored row `id`.
    fn hides(&self, id: &str) -> bool;

    /// The changed rows whose key is at least `start` and below `end`, in key
    /// order, or against it when `reverse` is set.
    fn between<'a>(
        &'a self,
        start: &[u8],
        end: Option<&[u8]>,
        reverse: bool,
    ) -> Box<dyn Iterator<Item = StagedIndexRow<'a>> + 'a>;
}

/// A changed row and the key it will have in the index: its encoded values,
/// ended by [`append_index_entry_id`](crate::key_codec::append_index_entry_id).
#[derive(Debug, Clone, Copy)]
pub struct StagedIndexRow<'a> {
    pub key: &'a [u8],
    pub payload: &'a PackedDocument,
}

impl Midge {
    pub(super) fn scan_staged_entries<E: From<CassieError>>(
        &self,
        tx: &AdapterTransaction,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        staged: &dyn StagedIndexRows,
        controls: &StorageRequestContext<'_>,
        visit: impl FnMut(&IndexMeta, &[u8], &[u8]) -> Result<bool, E>,
    ) -> Result<(), E> {
        let ScanKeys {
            data_prefix,
            start_key,
            end_key,
        } = ScanKeys::of(index, request)?;
        // A bound outside the index's own keys leaves that side open.
        let start = start_key
            .as_deref()
            .map(|key| key.strip_prefix(&*data_prefix));
        let end = end_key
            .as_deref()
            .map(|key| key.strip_prefix(&*data_prefix));
        let own = staged.between(
            start.flatten().unwrap_or_default(),
            end.flatten(),
            request.reverse,
        );
        let mut entries = MergedEntries {
            index,
            row_schema: Self::row_schema_from_descriptor_tx(tx, &index.collection)?,
            data_prefix,
            own: own.peekable(),
            reverse: request.reverse,
            remaining: request.limit.unwrap_or(usize::MAX),
            controls,
            visit,
        };
        if entries.remaining == 0 {
            return Ok(());
        }
        // Any number of the stored entries may be hidden, so only the merged
        // ones count towards the limit.
        let stored = ScalarIndexScanRequest {
            limit: None,
            ..request.clone()
        };
        self.scan_resolved_entries(tx, index, &stored, controls, |_, key, raw_value| {
            entries.visit_stored(staged, key, raw_value)
        })?;
        entries.visit_rest()
    }
}

struct MergedEntries<'a, V> {
    index: &'a IndexMeta,
    row_schema: RowSchema,
    data_prefix: Vec<u8>,
    own: Peekable<Box<dyn Iterator<Item = StagedIndexRow<'a>> + 'a>>,
    reverse: bool,
    /// How many more entries the scan returns.
    remaining: usize,
    controls: &'a StorageRequestContext<'a>,
    visit: V,
}

impl<E, V> MergedEntries<'_, V>
where
    E: From<CassieError>,
    V: FnMut(&IndexMeta, &[u8], &[u8]) -> Result<bool, E>,
{
    /// Visits the own entries that precede `key`, then `key` itself. Returns
    /// whether the scan goes on.
    fn visit_stored(
        &mut self,
        staged: &dyn StagedIndexRows,
        key: &[u8],
        raw_value: &[u8],
    ) -> Result<bool, E> {
        let stored = &key[self.data_prefix.len()..];
        let precedes = if self.reverse {
            Ordering::Greater
        } else {
            Ordering::Less
        };
        while let Some(row) = self.own.next_if(|row| row.key.cmp(stored) == precedes) {
            if !self.visit_own(row)? {
                return Ok(false);
            }
        }
        if staged.hides(&decode_scalar_index_id(self.index, key)?) {
            return Ok(true);
        }
        self.visit_entry(key, raw_value)
    }

    fn visit_rest(&mut self) -> Result<(), E> {
        while self.remaining > 0 {
            let Some(row) = self.own.next() else {
                break;
            };
            self.visit_own(row)?;
        }
        Ok(())
    }

    fn visit_own(&mut self, row: StagedIndexRow<'_>) -> Result<bool, E> {
        check_controls(self.controls)?;
        let payload = row.payload.unpack();
        let payload = scalar_index_canonical_payload(&self.row_schema, &payload);
        let fields = Midge::scalar_index_stored_fields(self.index, &payload);
        let key = [&self.data_prefix, row.key].concat();
        self.visit_entry(&key, &encode_covering_fields(&fields))
    }

    fn visit_entry(&mut self, key: &[u8], raw_value: &[u8]) -> Result<bool, E> {
        self.remaining = if (self.visit)(self.index, key, raw_value)? {
            self.remaining - 1
        } else {
            0
        };
        Ok(self.remaining > 0)
    }
}
