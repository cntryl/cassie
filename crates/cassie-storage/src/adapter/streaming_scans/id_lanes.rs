//! Typed lanes for named rows of a heap cursor's relation.
//!
//! An index-selected read decodes only the rows an index names, through the
//! same [`lane_proof::LaneProof`] as the sequential lane reader and in the
//! cursor's own snapshot. It never moves the cursor's scan position, so a
//! declined read leaves the whole relation to the ordinary scan.

use std::mem::size_of;

use cassie_core::types::lanes::RawLanes;

use super::{check_controls, lane_proof, CursorStorage, MidgeRowCursor};
use crate::adapter::{CassieError, Midge, StorageRequestContext};
use cassie_core::request::accounted::retained::{add, mul};

use super::typed_lanes::LanePage;

impl MidgeRowCursor {
    /// Decodes the visible rows named by `ids`, in that order, into typed lanes.
    /// A named row that is not visible in the snapshot is skipped, as a seek
    /// skips it.
    ///
    /// `Ok(None)` declines without reading further: the cursor does not read
    /// the statement snapshot, has started, holds a lookahead, the selection
    /// has no proven lane carrier, or a named row is outside the page proof.
    ///
    /// # Errors
    /// Propagates storage, interruption and admission failures.
    pub fn try_lanes_for_ids(
        &mut self,
        midge: &Midge,
        ids: &[String],
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<LanePage>, CassieError> {
        check_controls(controls)?;
        if self.storage != CursorStorage::Row
            || !self.tx.is_statement_snapshot()
            || self.pending.is_some()
            || self.last_key.is_some()
            || self.exhausted
        {
            return Ok(None);
        }
        let Some(fields) = self.projection.as_ref() else {
            return Ok(None);
        };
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
            lane_proof::LaneSelection::Proven(proof) => {
                self.read_named_lanes(midge, ids, controls, proof)
            }
            _ => Ok(None),
        };
        self.lane_selection = resolved;
        result
    }

    fn read_named_lanes(
        &self,
        midge: &Midge,
        ids: &[String],
        controls: &StorageRequestContext<'_>,
        proof: &lane_proof::LaneProof,
    ) -> Result<Option<LanePage>, CassieError> {
        let names = std::sync::Arc::clone(proof.names());
        let slot = add(size_of::<i64>(), size_of::<bool>())?;
        let bytes = add(
            mul(names.len(), size_of::<RawLanes>())?,
            mul(mul(names.len(), add(ids.len(), 1)?)?, slot)?,
        )?;
        let mut memory = controls.reserve_query_memory(bytes)?;
        let mut lanes = proof.builders(ids.len());
        let mut rows = 0_usize;
        for id in ids {
            if controls.is_canceled() {
                return Err(CassieError::QueryCanceled);
            }
            if rows.is_multiple_of(super::typed_lanes::DEADLINE_CHECK_ROWS)
                && controls.is_timed_out()
            {
                return Err(CassieError::DeadlineExceeded);
            }
            let key = Midge::row_key(self.row_schema.relation_id, id);
            let raw = midge.cached_row_get(&self.tx, self.row_schema.relation_id, &key)?;
            midge.record_query_scan_entry();
            if super::super::query_scan_control::should_cancel_controlled_query_scan(controls) {
                return Err(CassieError::QueryCanceled);
            }
            let Some(raw) = raw else {
                continue;
            };
            if !proof.push_row(&raw, &mut lanes, rows) {
                return Ok(None);
            }
            rows += 1;
        }
        let text = lanes
            .iter()
            .map(lane_proof::LaneBuilder::text_bytes)
            .try_fold(0usize, add)?;
        memory.try_grow(text)?;
        Ok(Some(LanePage::new(names, lanes, rows, memory)))
    }
}
