//! A typed-lane scan served from, or filling, the relation lane cache.
//!
//! Only a complete scan from the first row qualifies: a cursor that has
//! read nothing yet, with no column pruning, over a read-only snapshot whose
//! publication epoch is known. A hit serves every page from the entry; a
//! fill copies each decoded page and stores the whole relation once the
//! scan ends without meeting a row outside the proof.

use std::ops::RangeInclusive;
use std::sync::Arc;

use super::{
    lane_proof,
    typed_lanes::{LanePage, DEADLINE_CHECK_ROWS},
    CursorStorage, MidgeRowCursor, STORAGE_SCAN_PAGE_ENTRIES,
};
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
        selection: CachedSelection,
    },
}

#[derive(Debug, Default)]
pub(super) enum CachedSelection {
    #[default]
    Undecided,
    Whole,
    Packed {
        column: usize,
        bounds: RangeInclusive<i64>,
    },
}

impl CachedSelection {
    fn choose(
        entry: &CachedLanes,
        fields: &[String],
        filter: Option<&(&str, RangeInclusive<i64>)>,
    ) -> Self {
        let Some((field, bounds)) = filter else {
            return Self::Whole;
        };
        let Some(column) = fields.iter().position(|name| name.as_str() == *field) else {
            return Self::Whole;
        };
        if !entry.all_valid_integers() {
            return Self::Whole;
        }
        let values = entry.integer_column(column);
        let sample = &values[..values.len().min(DEADLINE_CHECK_ROWS)];
        // The one-page sample bounds the overhead of declining a dense filter.
        if sample
            .iter()
            .filter(|value| bounds.contains(*value))
            .count()
            > sample.len() / 2
        {
            return Self::Whole;
        }
        Self::Packed {
            column,
            bounds: bounds.clone(),
        }
    }
}

impl MidgeRowCursor {
    /// Proves the version seen by this exact cursor. A finished input owns
    /// the decoded columns, so this scan must not also fill the raw lane cache.
    #[doc(hidden)]
    pub fn prepare_finished_input(&mut self) -> Option<(u32, u64, u32, u64)> {
        if self.storage != CursorStorage::Row
            || self.last_key.is_some()
            || self.exhausted
            || self.pending.is_some()
            || self.pruning.is_some()
            || self.named.is_some()
            || !matches!(self.lane_cache, LaneCacheState::Undecided)
        {
            return None;
        }
        let relation = self.row_schema.relation_id;
        let (family, version) = self.tx.heap_input_version(relation)?;
        self.lane_cache = LaneCacheState::Off;
        Some((family, relation, self.row_schema.schema_version, version))
    }

    /// Whether the last lane page exhausted this heap cursor.
    #[doc(hidden)]
    #[must_use]
    pub const fn finished_input_exhausted(&self) -> bool {
        self.exhausted && self.pending.is_none()
    }

    pub(super) fn read_lanes_cached(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
        proof: &lane_proof::LaneProof,
        filter: Option<(&str, RangeInclusive<i64>)>,
    ) -> Result<Option<LanePage>, CassieError> {
        if matches!(self.lane_cache, LaneCacheState::Undecided) {
            self.lane_cache = self.decide_lane_cache(midge, proof);
        }
        let limit = limit.min(STORAGE_SCAN_PAGE_ENTRIES);
        if let LaneCacheState::Serving {
            entry,
            offset,
            selection,
        } = &mut self.lane_cache
        {
            if matches!(selection, CachedSelection::Undecided) {
                *selection = CachedSelection::choose(entry, proof.names(), filter.as_ref());
            }
            if let CachedSelection::Packed { column, bounds } = selection {
                if !filter.is_some_and(|(field, current)| {
                    field == proof.names()[*column].as_str() && current == *bounds
                }) {
                    return Err(CassieError::Execution(
                        "a packed cached scan cannot change its predicate".to_owned(),
                    ));
                }
                let page = pack_page(entry, proof, *offset, limit, controls, *column, bounds)?;
                *offset += page.examined_rows();
                self.exhausted = *offset == entry.rows();
                return Ok(Some(page));
            }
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
                None,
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
            Ok(entry) => LaneCacheState::Serving {
                entry,
                offset: 0,
                selection: CachedSelection::Undecided,
            },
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

fn pack_page(
    entry: &CachedLanes,
    proof: &lane_proof::LaneProof,
    start: usize,
    limit: usize,
    controls: &StorageRequestContext<'_>,
    column: usize,
    bounds: &RangeInclusive<i64>,
) -> Result<LanePage, CassieError> {
    let values = entry.integer_column(column);
    let mut positions = [0; STORAGE_SCAN_PAGE_ENTRIES];
    let mut kept = 0;
    let mut end = start;
    'page: for chunk in values[start..].chunks(DEADLINE_CHECK_ROWS) {
        controls.check_interruption()?;
        for value in chunk {
            let position = end;
            end += 1;
            if bounds.contains(value) {
                positions[kept] = position;
                kept += 1;
                if kept == limit {
                    break 'page;
                }
            }
        }
    }
    let (lanes, memory) = entry.pack_integers(&positions[..kept], controls)?;
    controls.check_interruption()?;
    Ok(LanePage::from_lanes(
        Arc::clone(proof.names()),
        lanes,
        kept,
        Some(end - start),
        memory,
    ))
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
