//! Typed lanes decoded straight from heap row blobs, without building a
//! JSON document or carrier value per row.
//!
//! [`lane_proof::LaneProof`] decides which rows qualify: a dense, current,
//! alias-free schema whose selected fields all have a native carrier, and
//! frames that carry every field in strict order. A row outside that proof
//! ends the page before it is consumed, so the document cursor reads it next
//! with its ordinary hooks, errors and NULL semantics.

use std::mem::size_of;
use std::ops::ControlFlow;

use cassie_core::types::lanes::RawLanes;

use super::{check_controls, key_encoding, lane_proof, CursorStorage, MidgeRowCursor};

/// Rows between deadline checks; cancellation is checked on every row.
pub(super) const DEADLINE_CHECK_ROWS: usize = 64;
use crate::adapter::{CassieError, Midge, QueryMemoryReservation, StorageRequestContext};
use cassie_core::request::accounted::retained::{add, mul};

/// Column-major typed lanes for consecutive visible heap rows.
pub struct LanePage {
    fields: std::sync::Arc<[String]>,
    lanes: Vec<RawLanes>,
    rows: usize,
    packed_examined_rows: Option<usize>,
    _memory: QueryMemoryReservation,
}

impl LanePage {
    /// A page of `rows` rows from finished lane builders and its charge.
    pub(super) fn new(
        fields: std::sync::Arc<[String]>,
        lanes: Vec<lane_proof::LaneBuilder>,
        rows: usize,
        memory: QueryMemoryReservation,
    ) -> Self {
        Self {
            fields,
            lanes: lanes
                .into_iter()
                .map(lane_proof::LaneBuilder::finish)
                .collect(),
            rows,
            packed_examined_rows: None,
            _memory: memory,
        }
    }

    /// A page of finished `lanes`, each `rows` long, and its charge.
    pub(super) fn from_lanes(
        fields: std::sync::Arc<[String]>,
        lanes: Vec<RawLanes>,
        rows: usize,
        packed_examined_rows: Option<usize>,
        memory: QueryMemoryReservation,
    ) -> Self {
        Self {
            fields,
            lanes,
            rows,
            packed_examined_rows,
            _memory: memory,
        }
    }

    /// The stored names of the selected fields, in lane order.
    #[must_use]
    pub fn fields(&self) -> &[String] {
        &self.fields
    }

    /// The same names as [`Self::fields`], shared by every page of one cursor.
    #[must_use]
    pub fn shared_fields(&self) -> &std::sync::Arc<[String]> {
        &self.fields
    }

    /// One lane per selected field, each `rows()` long.
    #[must_use]
    pub fn lanes(&self) -> &[RawLanes] {
        &self.lanes
    }

    /// Takes the lanes; the page's charge is released when the page drops.
    pub fn take_lanes(&mut self) -> Vec<RawLanes> {
        std::mem::take(&mut self.lanes)
    }

    /// Rows decoded; zero means the source is exhausted.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Visible rows examined to produce this page, including discarded cached positions.
    #[doc(hidden)]
    #[must_use]
    pub fn examined_rows(&self) -> usize {
        self.packed_examined_rows.unwrap_or(self.rows)
    }

    #[doc(hidden)]
    #[must_use]
    pub fn is_packed(&self) -> bool {
        self.packed_examined_rows.is_some()
    }
}

impl MidgeRowCursor {
    /// Decodes up to `limit` visible rows into typed lanes.
    ///
    /// `Ok(None)` declines without consuming anything: the selection has no
    /// proven lane carrier, the cursor holds a lookahead, or the next row
    /// is outside the page proof. A page with rows stops before such a row.
    ///
    /// # Errors
    /// Propagates storage, interruption and admission failures.
    pub fn try_next_lanes(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<LanePage>, CassieError> {
        self.try_next_lanes_inner(midge, limit, controls, None)
    }

    /// Packs a bounded page from a proven cached integer projection when selective.
    /// The caller must apply the ordinary predicate to every emitted row.
    ///
    /// # Errors
    /// Returns request-control, storage and admission errors.
    #[doc(hidden)]
    pub fn try_next_lanes_with_integer_filter(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
        field: &str,
        bounds: std::ops::RangeInclusive<i64>,
    ) -> Result<Option<LanePage>, CassieError> {
        self.try_next_lanes_inner(midge, limit, controls, Some((field, bounds)))
    }

    fn try_next_lanes_inner(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
        filter: Option<(&str, std::ops::RangeInclusive<i64>)>,
    ) -> Result<Option<LanePage>, CassieError> {
        check_controls(controls)?;
        if self.storage != CursorStorage::Row || self.pending.is_some() || limit == 0 {
            return Ok(None);
        }
        let Some(fields) = self.projection.as_ref() else {
            return Ok(None);
        };
        #[cfg(any(test, feature = "storage-test-hooks"))]
        if self.named.is_none()
            && midge
                .sequential_lanes_disabled
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(None);
        }
        if !midge.is_remote() {
            self.ahead.discard();
        }
        let resolved = match std::mem::take(&mut self.lane_selection) {
            lane_proof::LaneSelection::Unresolved => {
                lane_proof::LaneProof::resolve(&self.row_schema, fields).map_or(
                    lane_proof::LaneSelection::Declined,
                    lane_proof::LaneSelection::Proven,
                )
            }
            resolved => resolved,
        };
        let result = match &resolved {
            lane_proof::LaneSelection::Proven(proof) if self.named.is_some() => {
                self.next_named_lanes(midge, limit, controls, proof)
            }
            lane_proof::LaneSelection::Proven(proof) => {
                self.read_lanes_cached(midge, limit, controls, proof, filter)
            }
            _ => Ok(None),
        };
        self.lane_selection = resolved;
        result
    }

    pub(super) fn read_lanes(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
        proof: &lane_proof::LaneProof,
    ) -> Result<Option<LanePage>, CassieError> {
        let names = std::sync::Arc::clone(proof.names());
        // One storage page at most, so the fixed lane slots never outgrow their charge.
        let limit = limit.min(super::STORAGE_SCAN_PAGE_ENTRIES);
        let slot = add(size_of::<i64>(), size_of::<bool>())?;
        let bytes = add(
            mul(names.len(), size_of::<RawLanes>())?,
            mul(mul(names.len(), add(limit, 1)?)?, slot)?,
        )?;
        let mut memory = controls.reserve_query_memory(bytes)?;
        let mut lanes = proof.builders(limit);
        let mut rows = 0usize;
        let mut stopped = false;
        while !self.exhausted && !stopped && rows < limit {
            let (page_stopped, page_rows) =
                self.read_lane_page(midge, limit - rows, controls, proof, &mut lanes, rows)?;
            stopped = page_stopped;
            rows += page_rows;
            let text = lanes
                .iter()
                .map(lane_proof::LaneBuilder::variable_bytes)
                .try_fold(0usize, add)?;
            if let Some(grow) = text.checked_sub(memory.bytes().saturating_sub(bytes)) {
                memory.try_grow(grow).map_err(CassieError::from)?;
            }
        }
        if rows == 0 && stopped {
            return Ok(None);
        }
        Ok(Some(LanePage {
            fields: names,
            lanes: lanes
                .into_iter()
                .map(lane_proof::LaneBuilder::finish)
                .collect(),
            rows,
            packed_examined_rows: None,
            _memory: memory,
        }))
    }

    /// Reads one storage page after `rows` already decoded; returns whether it
    /// stopped before an unproven row, and the rows it decoded.
    fn read_lane_page(
        &mut self,
        midge: &Midge,
        remaining: usize,
        controls: &StorageRequestContext<'_>,
        proof: &lane_proof::LaneProof,
        lanes: &mut [lane_proof::LaneBuilder],
        rows: usize,
    ) -> Result<(bool, usize), CassieError> {
        if midge.is_remote() {
            if self.ahead.is_empty() {
                self.read_ahead(midge, remaining, controls)?;
            }
            if self.exhausted || !self.ahead.is_empty() {
                return self.take_lanes_ahead(midge, remaining, controls, proof, lanes, rows);
            }
        }
        let storage_limit = remaining.clamp(1, super::STORAGE_SCAN_PAGE_ENTRIES);
        let (mut query_key_memory, query) = self.query_for_next_page(controls, storage_limit)?;
        let mut scanned = 0usize;
        let mut decoded = 0usize;
        // Where the next page starts, copied only on the row a page ends on:
        // after the last row consumed, or at a row left for the document
        // cursor. A page that runs out below its limit exhausts the cursor.
        let mut resume: Option<(Vec<u8>, bool)> = None;
        let prefix = &self.prefix;
        // `None` while the page reads on; `Some(stopped)` once it ends early.
        midge.record_query_scan_opened();
        let ended = self
            .tx
            .try_fold_scan(&query, None, |_, raw_key, raw_value| {
                if controls.is_canceled() {
                    return Err(CassieError::QueryCanceled);
                }
                if scanned.is_multiple_of(DEADLINE_CHECK_ROWS) && controls.is_timed_out() {
                    return Err(CassieError::DeadlineExceeded);
                }
                scanned = scanned.saturating_add(1);
                if key_encoding::has_utf8_suffix_after_prefix(raw_key, prefix) {
                    if !proof.push_row(raw_value, lanes, rows + decoded) {
                        // Leave this row unconsumed for the document cursor.
                        resume = Some((raw_key.to_vec(), true));
                        return Ok(ControlFlow::Break(Some(true)));
                    }
                    decoded += 1;
                }
                midge.record_query_scan_entry();
                if super::super::should_cancel_controlled_query_scan(controls) {
                    return Err(CassieError::QueryCanceled);
                }
                let done = decoded >= remaining;
                if done || scanned == storage_limit {
                    resume = Some((raw_key.to_vec(), false));
                }
                Ok(if done {
                    ControlFlow::Break(Some(false))
                } else {
                    ControlFlow::Continue(None)
                })
            })?;
        drop(query);
        query_key_memory.shrink_to(self.prefix.len());
        let stopped = ended.unwrap_or_else(|| {
            if scanned < storage_limit {
                self.exhausted = true;
            }
            false
        });
        if let Some((key, at)) = resume {
            let key_memory = controls.reserve_query_memory(key.len())?;
            if at {
                self.resume_at(key, key_memory);
            } else {
                self.remember_last_key(key, key_memory);
            }
        }
        Ok((stopped, decoded))
    }

    /// Fills the buffer from one storage scan. It stays empty when the request
    /// has no room for it.
    fn read_ahead(
        &mut self,
        midge: &Midge,
        wanted: usize,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        let limit = self.ahead.page_entries(wanted);
        let (_query_key_memory, query) = self.query_for_next_page(controls, limit)?;
        midge.record_query_scan_opened();
        let mut scan = self.tx.scan(&query).map_err(CassieError::from)?;
        self.ahead.fill(&mut scan, limit, controls);
        check_controls(controls)?;
        self.exhausted = self.ahead.is_empty() && self.ahead.ends_range();
        Ok(())
    }

    /// Decodes buffered rows, with the result of [`Self::read_lane_page`].
    fn take_lanes_ahead(
        &mut self,
        midge: &Midge,
        remaining: usize,
        controls: &StorageRequestContext<'_>,
        proof: &lane_proof::LaneProof,
        lanes: &mut [lane_proof::LaneBuilder],
        rows: usize,
    ) -> Result<(bool, usize), CassieError> {
        let mut decoded = 0usize;
        let mut stopped = false;
        let mut last = None;
        while decoded < remaining {
            if controls.is_canceled() {
                return Err(CassieError::QueryCanceled);
            }
            if decoded.is_multiple_of(DEADLINE_CHECK_ROWS) && controls.is_timed_out() {
                return Err(CassieError::DeadlineExceeded);
            }
            let Some((raw_key, raw_value)) = self.ahead.first() else {
                break;
            };
            if key_encoding::has_utf8_suffix_after_prefix(raw_key, &self.prefix) {
                if !proof.push_row(raw_value, lanes, rows + decoded) {
                    // The document cursor takes this row from the buffer.
                    stopped = true;
                    break;
                }
                decoded += 1;
            }
            midge.record_query_scan_entry();
            if super::super::should_cancel_controlled_query_scan(controls) {
                return Err(CassieError::QueryCanceled);
            }
            last = self.ahead.pop().map(|(key, _)| key);
        }
        if let Some(key) = last {
            let memory = controls.reserve_query_memory(key.len())?;
            self.remember_last_key(key.to_vec(), memory);
        }
        self.exhausted |= self.ahead.is_empty() && self.ahead.ends_range();
        Ok((stopped, decoded))
    }
}
