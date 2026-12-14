//! A typed-lane scan served from, or filling, the relation lane cache.
//!
//! Only a complete scan from the first row qualifies: a cursor that has
//! read nothing yet, with no column pruning, over a read-only snapshot whose
//! publication epoch is known. A hit serves every page from the entry; a
//! fill copies each decoded page and stores the whole relation once the
//! scan ends without meeting a row outside the proof.

use std::sync::Arc;

use super::{lane_proof, typed_lanes::LanePage, CursorStorage, MidgeRowCursor};
use crate::adapter::lane_cache::{CachedLanes, LaneCacheKey, LaneFill};
use crate::adapter::{CassieError, Midge, StorageRequestContext};

#[derive(Debug, Default)]
pub(super) enum LaneCacheState {
    #[default]
    Undecided,
    Off,
    Filling(LaneFill),
    Serving {
        entry: Arc<CachedLanes>,
        offset: usize,
    },
}

impl MidgeRowCursor {
    pub(super) fn read_lanes_cached(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
        proof: &lane_proof::LaneProof,
    ) -> Result<Option<LanePage>, CassieError> {
        if matches!(self.lane_cache, LaneCacheState::Undecided) {
            self.lane_cache = self.decide_lane_cache(midge, proof);
        }
        let limit = limit.min(super::STORAGE_SCAN_PAGE_ENTRIES);
        if let LaneCacheState::Serving { entry, offset } = &mut self.lane_cache {
            let start = *offset;
            let end = start.saturating_add(limit).min(entry.rows());
            let memory = controls.reserve_query_memory(entry.slice_bytes(start, end))?;
            let lanes = entry.slice(start, end);
            *offset = end;
            if end == entry.rows() {
                self.exhausted = true;
            }
            return Ok(Some(LanePage::from_lanes(
                Arc::clone(proof.names()),
                lanes,
                end - start,
                memory,
            )));
        }
        let page = self.read_lanes(midge, limit, controls, proof)?;
        let state = std::mem::take(&mut self.lane_cache);
        self.lane_cache = match (state, &page) {
            (LaneCacheState::Filling(mut fill), Some(page)) => {
                // A short page that did not exhaust the cursor stopped before
                // a row outside the proof: the relation is not wholly proven.
                let stopped = !self.exhausted && page.rows() < limit;
                if stopped || !fill.push(page.lanes(), page.rows()) {
                    LaneCacheState::Off
                } else if self.exhausted {
                    midge.lane_cache.insert(fill);
                    LaneCacheState::Off
                } else {
                    LaneCacheState::Filling(fill)
                }
            }
            _ => LaneCacheState::Off,
        };
        Ok(page)
    }

    fn decide_lane_cache(&self, midge: &Midge, proof: &lane_proof::LaneProof) -> LaneCacheState {
        let fresh = self.storage == CursorStorage::Row
            && self.last_key.is_none()
            && !self.exhausted
            && self.pending.is_none()
            && self.pruning.is_none();
        let Some((epochs, epoch)) = self.tx.heap_snapshot().filter(|_| fresh) else {
            return LaneCacheState::Off;
        };
        let key = LaneCacheKey {
            family: Arc::as_ptr(epochs) as usize,
            relation: self.row_schema.relation_id,
            proof: proof.cache_key(),
        };
        match midge.lane_cache.lookup(key, epoch, epochs) {
            Ok(entry) => LaneCacheState::Serving { entry, offset: 0 },
            Err(Some(fill)) => LaneCacheState::Filling(fill),
            Err(None) => LaneCacheState::Off,
        }
    }

    /// The document reader takes over this cursor: a fill can no longer see
    /// every row, and a served scan has no storage position to resume from.
    pub(super) fn leave_lane_cache(&mut self) -> Result<(), CassieError> {
        match std::mem::replace(&mut self.lane_cache, LaneCacheState::Off) {
            LaneCacheState::Serving { .. } if !self.exhausted => Err(CassieError::Execution(
                "a cached lane scan cannot continue as a document scan".to_owned(),
            )),
            _ => Ok(()),
        }
    }
}

impl Midge {
    /// Sets the lane cache byte budget; zero disables the cache.
    pub fn configure_lane_cache_budget(&self, bytes: usize) {
        self.lane_cache.set_budget(bytes);
    }

    /// Lane cache activity and residency.
    #[must_use]
    pub fn lane_cache_metrics(&self) -> crate::adapter::LaneCacheMetrics {
        self.lane_cache.metrics()
    }
}
