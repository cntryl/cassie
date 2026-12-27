//! Reading only the rows that the caller names.
//!
//! An index can name the rows that a filter may accept. A heap cursor then
//! reads those rows by their keys, in the order and through the decoders of a
//! scan, so a reader works the same whether or not it is restricted.

use std::mem::size_of;
use std::sync::Arc;

use cassie_core::types::lanes::RawLanes;

use super::{
    accounted_page, check_controls, lane_proof, projection, push_accounted_document,
    typed_lanes::{LanePage, DEADLINE_CHECK_ROWS},
    AccountedDocument, CursorStorage, MidgeRowCursor, PageRead, STORAGE_SCAN_PAGE_ENTRIES,
};
use crate::adapter::{CassieError, Midge, QueryMemoryReservation, StorageRequestContext};
use cassie_core::request::accounted::retained::{add, mul};

/// The ids of the only rows that a reader needs, in scan order.
#[derive(Debug)]
pub struct NamedRows {
    ids: Vec<String>,
    _memory: Vec<QueryMemoryReservation>,
}

impl NamedRows {
    /// Takes distinct `ids`, in any order, and the reservations that cover them.
    #[must_use]
    pub fn new(mut ids: Vec<String>, memory: Vec<QueryMemoryReservation>) -> Self {
        ids.sort_unstable();
        Self {
            ids,
            _memory: memory,
        }
    }

    #[must_use]
    pub fn ids(&self) -> &[String] {
        &self.ids
    }
}

impl PartialEq for NamedRows {
    fn eq(&self, other: &Self) -> bool {
        self.ids == other.ids
    }
}

impl Eq for NamedRows {}

/// How far a cursor is in the rows it reads by name.
#[derive(Debug)]
pub(super) struct NamedRead {
    rows: Arc<NamedRows>,
    next: usize,
}

impl MidgeRowCursor {
    /// Makes a cursor that nobody has read yet return only `rows`. Returns
    /// whether it does. The cursor of a column table cannot read rows by their
    /// ids, and still returns all of them.
    #[must_use]
    pub fn restrict_to(&mut self, rows: Arc<NamedRows>) -> bool {
        let applies = self.storage == CursorStorage::Row
            && self.last_key.is_none()
            && self.pending.is_none()
            && !self.exhausted;
        if applies {
            self.named = Some(NamedRead { rows, next: 0 });
        }
        applies
    }

    /// Reads the next named rows until there are `limit` documents.
    pub(super) fn read_named_documents(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
        documents: &mut Vec<AccountedDocument>,
        read: PageRead,
    ) -> Result<(), CassieError> {
        let integers = projection::PageIntegers::default();
        while documents.len() < limit {
            check_controls(controls)?;
            let Some(named) = self.named.as_mut() else {
                return Ok(());
            };
            let Some(id) = named.rows.ids.get(named.next) else {
                self.exhausted = true;
                return Ok(());
            };
            let key = Midge::row_key(self.row_schema.relation_id, id);
            named.next += 1;
            let raw = midge.cached_row_get(&self.tx, self.row_schema.relation_id, &key)?;
            midge.record_query_scan_entry();
            if super::super::should_cancel_controlled_query_scan(controls) {
                return Err(CassieError::QueryCanceled);
            }
            let Some(raw) = raw else {
                continue;
            };
            let retained_bytes = accounted_page::provisional_page_bytes(
                &mut self.decode_terms,
                &self.row_schema,
                self.projection.as_ref(),
                self.include_historical_aliases,
                key.len(),
                raw.len(),
            )?;
            let document = AccountedDocument::try_build_fresh_decode_optional(
                controls,
                retained_bytes,
                || self.decode_heap_row(&key, &raw, read, &integers),
            )?;
            if let Some(document) = document {
                push_accounted_document(documents, document)?;
            }
        }
        Ok(())
    }

    /// Decodes the next named rows, up to `limit` of them, into typed lanes.
    /// `Ok(None)` leaves the next row, which is outside the proof, unconsumed.
    pub(super) fn next_named_lanes(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
        proof: &lane_proof::LaneProof,
    ) -> Result<Option<LanePage>, CassieError> {
        let limit = limit.min(STORAGE_SCAN_PAGE_ENTRIES);
        while let Some(named) = self.named.as_ref() {
            let (rows, start) = (Arc::clone(&named.rows), named.next);
            let end = rows.ids.len().min(start.saturating_add(limit));
            let (page, read) = self.named_lanes(midge, &rows.ids[start..end], controls, proof)?;
            let next = start + read;
            self.named = Some(NamedRead { rows, next });
            let stopped = next < end;
            if page.rows() > 0 || stopped {
                return Ok((page.rows() > 0).then_some(page));
            }
            // None of these rows is visible. An empty page ends the cursor.
            if start == end {
                self.exhausted = true;
                return Ok(Some(page));
            }
        }
        Ok(None)
    }

    /// Decodes the visible rows of `ids`, in that order, into typed lanes, and
    /// returns how many ids it consumed: it stops before the first row that is
    /// outside the proof.
    pub(super) fn named_lanes(
        &self,
        midge: &Midge,
        ids: &[String],
        controls: &StorageRequestContext<'_>,
        proof: &lane_proof::LaneProof,
    ) -> Result<(LanePage, usize), CassieError> {
        let names = Arc::clone(proof.names());
        let slot = add(size_of::<i64>(), size_of::<bool>())?;
        let bytes = add(
            mul(names.len(), size_of::<RawLanes>())?,
            mul(mul(names.len(), add(ids.len(), 1)?)?, slot)?,
        )?;
        let mut memory = controls.reserve_query_memory(bytes)?;
        let mut lanes = proof.builders(ids.len());
        let mut rows = 0_usize;
        let mut consumed = 0_usize;
        for id in ids {
            if controls.is_canceled() {
                return Err(CassieError::QueryCanceled);
            }
            if consumed.is_multiple_of(DEADLINE_CHECK_ROWS) && controls.is_timed_out() {
                return Err(CassieError::DeadlineExceeded);
            }
            let key = Midge::row_key(self.row_schema.relation_id, id);
            let raw = midge.cached_row_get(&self.tx, self.row_schema.relation_id, &key)?;
            midge.record_query_scan_entry();
            if super::super::should_cancel_controlled_query_scan(controls) {
                return Err(CassieError::QueryCanceled);
            }
            if let Some(raw) = raw {
                if !proof.push_row(&raw, &mut lanes, rows) {
                    break;
                }
                rows += 1;
            }
            consumed += 1;
        }
        let text = lanes
            .iter()
            .map(lane_proof::LaneBuilder::variable_bytes)
            .try_fold(0usize, add)?;
        memory.try_grow(text)?;
        Ok((LanePage::new(names, lanes, rows, memory), consumed))
    }
}
