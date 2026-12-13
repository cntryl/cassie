//! Integer lanes decoded straight from heap row blobs, without building a
//! JSON document or carrier value per row.
//!
//! The page proof is the one typed document reads already use
//! (`projection::Selection`): a dense, current, alias-free schema whose
//! selected fields are all `INTEGER`, and frames that carry every field
//! non-NULL in strict order. A row outside that proof ends the page before
//! it is consumed, so the document cursor reads it next with its ordinary
//! hooks, errors and NULL semantics.

use std::mem::size_of;

use super::{check_controls, key_encoding, projection, CursorStorage, MidgeRowCursor};

/// Rows between deadline checks; cancellation is checked on every row.
const DEADLINE_CHECK_ROWS: usize = 64;
use crate::adapter::{CassieError, Midge, QueryMemoryReservation, StorageRequestContext};
use cassie_core::request::accounted::retained::{add, mul};

/// Column-major integer lanes for consecutive visible heap rows.
pub struct IntegerLanePage {
    fields: Vec<String>,
    lanes: Vec<Vec<i64>>,
    rows: usize,
    _memory: QueryMemoryReservation,
}

impl IntegerLanePage {
    /// The stored names of the selected fields, in lane order.
    #[must_use]
    pub fn fields(&self) -> &[String] {
        &self.fields
    }

    /// One lane per selected field, each `rows()` long.
    #[must_use]
    pub fn lanes(&self) -> &[Vec<i64>] {
        &self.lanes
    }

    /// Takes the lanes; the page's charge is released when the page drops.
    pub fn take_lanes(&mut self) -> Vec<Vec<i64>> {
        std::mem::take(&mut self.lanes)
    }

    /// Rows decoded; zero means the source is exhausted.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }
}

impl MidgeRowCursor {
    /// Decodes up to `limit` visible rows into integer lanes.
    ///
    /// `Ok(None)` declines without consuming anything: the selection is not
    /// provably integer-only, the cursor holds a lookahead, or the next row
    /// is outside the page proof. A page with rows stops before such a row.
    ///
    /// # Errors
    /// Propagates storage, interruption and admission failures.
    pub fn try_next_integer_lanes(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<IntegerLanePage>, CassieError> {
        check_controls(controls)?;
        if self.storage != CursorStorage::Row || self.pending.is_some() || limit == 0 {
            return Ok(None);
        }
        let Some(fields) = self.projection.as_ref() else {
            return Ok(None);
        };
        let resolved = match std::mem::take(&mut self.lane_selection) {
            projection::LaneSelection::Unresolved => {
                projection::Selection::resolve(&self.row_schema, fields).map_or(
                    projection::LaneSelection::Declined,
                    projection::LaneSelection::Proven,
                )
            }
            resolved => resolved,
        };
        let result = match &resolved {
            projection::LaneSelection::Proven(selection) => {
                self.read_integer_lanes(midge, limit, controls, selection)
            }
            _ => Ok(None),
        };
        self.lane_selection = resolved;
        result
    }

    fn read_integer_lanes(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
        selection: &projection::Selection,
    ) -> Result<Option<IntegerLanePage>, CassieError> {
        let width = selection.len();
        let names = selection
            .names(&self.row_schema)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        // One storage page at most, so the lanes never outgrow their charge.
        let limit = limit.min(super::STORAGE_SCAN_PAGE_ENTRIES);
        let capacity = limit;
        let bytes = add(
            mul(width, size_of::<Vec<i64>>())?,
            mul(mul(width, capacity)?, size_of::<i64>())?,
        )?;
        let memory = controls.reserve_query_memory(bytes)?;
        let mut lanes = vec![Vec::with_capacity(capacity); width];
        let mut rows = 0usize;
        let mut stopped = false;
        while !self.exhausted && !stopped && rows < limit {
            stopped = self.read_lane_page(midge, limit - rows, controls, selection, &mut lanes)?;
            rows = lanes.first().map_or(0, Vec::len);
        }
        if rows == 0 && stopped {
            return Ok(None);
        }
        Ok(Some(IntegerLanePage {
            fields: names,
            lanes,
            rows,
            _memory: memory,
        }))
    }

    /// Reads one storage page; `true` when it stopped before an unproven row.
    fn read_lane_page(
        &mut self,
        midge: &Midge,
        remaining: usize,
        controls: &StorageRequestContext<'_>,
        selection: &projection::Selection,
        lanes: &mut [Vec<i64>],
    ) -> Result<bool, CassieError> {
        let storage_limit = remaining.clamp(1, super::STORAGE_SCAN_PAGE_ENTRIES);
        let (mut query_key_memory, query) = self.query_for_next_page(controls, storage_limit)?;
        let mut scan = self.tx.scan(&query).map_err(CassieError::from)?;
        drop(query);
        query_key_memory.shrink_to(self.prefix.len());
        let mut scanned = 0usize;
        let mut decoded = 0usize;
        // The last consumed key is copied out once, when the page ends.
        let mut consumed = None;
        let stopped = loop {
            if decoded >= remaining {
                break false;
            }
            if controls.is_canceled() {
                return Err(CassieError::QueryCanceled);
            }
            if scanned.is_multiple_of(DEADLINE_CHECK_ROWS) && controls.is_timed_out() {
                return Err(CassieError::DeadlineExceeded);
            }
            let Some(entry) = scan.next() else {
                if scanned < storage_limit {
                    self.exhausted = true;
                }
                break false;
            };
            let (raw_key, raw_value) = entry.map_err(CassieError::from)?;
            scanned = scanned.saturating_add(1);
            if key_encoding::has_utf8_suffix_after_prefix(&raw_key, &self.prefix) {
                let Some(values) = selection.decode_values(&self.row_schema, &raw_value) else {
                    // Leave this row unconsumed for the document cursor.
                    break true;
                };
                for (lane, value) in lanes.iter_mut().zip(values) {
                    lane.push(value);
                }
                decoded += 1;
            }
            midge.record_query_scan_entry();
            if super::super::query_scan_control::should_cancel_controlled_query_scan(controls) {
                return Err(CassieError::QueryCanceled);
            }
            consumed = Some(raw_key);
        };
        if let Some(key) = consumed {
            let key_memory = controls.reserve_query_memory(key.len())?;
            self.last_key = Some(key.to_vec());
            self.last_key_memory = Some(key_memory);
        }
        Ok(stopped)
    }
}
