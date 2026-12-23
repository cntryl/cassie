//! Typed lanes for named rows of a heap cursor's relation.
//!
//! An index-selected read decodes only the rows an index names, through the
//! same [`lane_proof::LaneProof`] as the sequential lane reader and in the
//! cursor's own snapshot. It never moves the cursor's scan position, so a
//! declined read leaves the whole relation to the ordinary scan.

use super::{check_controls, lane_proof, typed_lanes::LanePage, CursorStorage, MidgeRowCursor};
use crate::adapter::{CassieError, Midge, StorageRequestContext};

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
                let (page, consumed) = self.named_lanes(midge, ids, controls, proof)?;
                Ok((consumed == ids.len()).then_some(page))
            }
            _ => Ok(None),
        };
        self.lane_selection = resolved;
        result
    }
}
