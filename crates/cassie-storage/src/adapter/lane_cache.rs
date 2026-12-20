//! Decoded typed lanes of whole heap relations, kept across statements.
//!
//! An entry holds every row of one relation decoded under one lane proof,
//! read by a snapshot whose publication epoch was known. It serves another
//! snapshot with a known epoch only while the relation has not changed after
//! the older of the two epochs, so both snapshots see the same rows. See
//! `publication/change_epochs.rs` for how epochs and changes are recorded.
//!
//! A relation is filled only on its second unchanged scan, so tables that
//! change between every read never pay for the copy. Entries are bounded by a
//! byte budget and evicted least recently used first.

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::Arc;

use cassie_core::types::lanes::{LaneValidity, RawLanes};
use cassie_core::types::Value;
use parking_lot::Mutex;

use super::publication::ChangeEpochs;

/// The default byte budget for cached lanes.
pub const DEFAULT_LANE_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Relations remembered as scanned once, awaiting a second unchanged scan.
const MAX_CANDIDATES: usize = 4096;

/// One relation's lanes under one proof in one database family.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct LaneCacheKey {
    /// The family's change tracker identity: trackers live for the process.
    pub(super) family: usize,
    pub(super) relation: u64,
    /// The lane proof's identity: frame prefix, selected fields and kinds.
    pub(super) proof: Vec<u8>,
}

/// Every row of a relation decoded under one proof, at a snapshot epoch.
#[derive(Debug)]
pub(super) struct CachedLanes {
    epoch: u64,
    rows: usize,
    lanes: Vec<RawLanes>,
    bytes: usize,
}

impl CachedLanes {
    pub(super) fn rows(&self) -> usize {
        self.rows
    }

    /// Rows `start..end` of every lane.
    pub(super) fn slice(&self, start: usize, end: usize) -> Vec<RawLanes> {
        self.lanes
            .iter()
            .map(|lane| slice_lanes(lane, start, end))
            .collect()
    }

    /// The bytes a slice of `rows` rows from `start` holds.
    pub(super) fn slice_bytes(&self, start: usize, end: usize) -> usize {
        self.lanes
            .iter()
            .map(|lane| lane_slice_bytes(lane, start, end))
            .sum()
    }

    /// Whether this complete projection supports direct integer packing.
    pub(super) fn all_valid_integers(&self) -> bool {
        self.lanes.iter().all(|lane| {
            matches!(lane, RawLanes::I64 { values, validity: LaneValidity::AllValid }
                if values.len() == self.rows)
        })
    }

    pub(super) fn integer_column(&self, column: usize) -> &[i64] {
        let RawLanes::I64 { values, .. } = &self.lanes[column] else {
            unreachable!("validated native integer projection");
        };
        values
    }

    pub(super) fn pack_integers(
        &self,
        positions: &[usize],
        controls: &super::StorageRequestContext<'_>,
    ) -> Result<(Vec<RawLanes>, super::QueryMemoryReservation), super::CassieError> {
        use cassie_core::request::accounted::retained::{add, mul};

        let bytes = mul(
            self.lanes.len(),
            add(
                size_of::<RawLanes>(),
                mul(positions.len(), size_of::<i64>())?,
            )?,
        )?;
        let memory = controls.reserve_query_memory(bytes)?;
        let lanes = (0..self.lanes.len())
            .map(|column| {
                let values = self.integer_column(column);
                RawLanes::I64 {
                    values: positions.iter().map(|&position| values[position]).collect(),
                    validity: LaneValidity::AllValid,
                }
            })
            .collect();
        Ok((lanes, memory))
    }
}

/// Lanes accumulating across one cursor's pages until its scan completes.
#[derive(Debug)]
pub(super) struct LaneFill {
    key: LaneCacheKey,
    epoch: u64,
    rows: usize,
    lanes: Vec<RawLanes>,
    bytes: usize,
    budget: usize,
}

impl LaneFill {
    /// Appends one page; `false` once the fill outgrows the cache budget.
    pub(super) fn push(&mut self, page: &[RawLanes], rows: usize) -> bool {
        if self.lanes.is_empty() {
            self.lanes = page.iter().map(empty_like).collect();
        }
        if page.len() != self.lanes.len() {
            return false;
        }
        for (lane, extra) in self.lanes.iter_mut().zip(page) {
            if !append_lanes(lane, extra) {
                return false;
            }
        }
        self.rows += rows;
        self.bytes = self.lanes.iter().map(lanes_bytes).sum::<usize>() + entry_overhead(&self.key);
        self.bytes <= self.budget
    }
}

/// Cache activity counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct LaneCacheMetrics {
    pub hits: u64,
    pub misses: u64,
    pub fills: u64,
    pub evictions: u64,
    pub invalidations: u64,
    pub entries: u64,
    pub bytes: u64,
    pub max_bytes: u64,
}

#[derive(Debug)]
pub(super) struct LaneCache {
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    budget: usize,
    bytes: usize,
    tick: u64,
    entries: HashMap<LaneCacheKey, (Arc<CachedLanes>, u64)>,
    candidates: HashMap<LaneCacheKey, u64>,
    metrics: LaneCacheMetrics,
}

impl Default for LaneCache {
    fn default() -> Self {
        Self::new(DEFAULT_LANE_CACHE_MAX_BYTES)
    }
}

impl LaneCache {
    pub(super) fn new(budget: usize) -> Self {
        Self {
            state: Mutex::new(State {
                budget,
                bytes: 0,
                tick: 0,
                entries: HashMap::new(),
                candidates: HashMap::new(),
                metrics: LaneCacheMetrics::default(),
            }),
        }
    }

    /// Sets the byte budget, evicting entries beyond it; zero disables the cache.
    pub(super) fn set_budget(&self, budget: usize) {
        let mut state = self.state.lock();
        state.budget = budget;
        state.evict_to(budget);
        if budget == 0 {
            state.candidates.clear();
        }
    }

    /// The entry for `key` that holds the rows a snapshot at `epoch` sees,
    /// or `None`, together with a fill to start when this scan should
    /// populate the cache.
    pub(super) fn lookup(
        &self,
        key: LaneCacheKey,
        epoch: u64,
        epochs: &ChangeEpochs,
    ) -> Result<Arc<CachedLanes>, Option<LaneFill>> {
        let mut state = self.state.lock();
        if state.budget == 0 {
            return Err(None);
        }
        state.tick += 1;
        let tick = state.tick;
        if let Some((entry, used)) = state.entries.get_mut(&key) {
            if epochs.unchanged_since(key.relation, entry.epoch.min(epoch)) {
                *used = tick;
                let entry = Arc::clone(entry);
                state.metrics.hits += 1;
                return Ok(entry);
            }
            let bytes = entry.bytes;
            state.entries.remove(&key);
            state.bytes -= bytes;
            state.metrics.invalidations += 1;
        }
        state.metrics.misses += 1;
        let seen = state.candidates.get(&key).copied();
        if seen.is_some_and(|seen| epochs.unchanged_since(key.relation, seen.min(epoch))) {
            state.candidates.remove(&key);
            let budget = state.budget;
            return Err(Some(LaneFill {
                key,
                epoch,
                rows: 0,
                lanes: Vec::new(),
                bytes: 0,
                budget,
            }));
        }
        if state.candidates.len() >= MAX_CANDIDATES {
            state.candidates.clear();
        }
        state.candidates.insert(key, epoch);
        Err(None)
    }

    /// Stores a completed fill, evicting least recently used entries.
    pub(super) fn insert(&self, fill: LaneFill) {
        let mut state = self.state.lock();
        if fill.bytes > state.budget {
            return;
        }
        let budget = state.budget - fill.bytes;
        state.evict_to(budget);
        state.tick += 1;
        let tick = state.tick;
        let entry = Arc::new(CachedLanes {
            epoch: fill.epoch,
            rows: fill.rows,
            lanes: fill.lanes,
            bytes: fill.bytes,
        });
        if let Some((replaced, _)) = state.entries.insert(fill.key, (entry, tick)) {
            state.bytes -= replaced.bytes;
        }
        state.bytes += fill.bytes;
        state.metrics.fills += 1;
    }

    pub(super) fn metrics(&self) -> LaneCacheMetrics {
        let state = self.state.lock();
        LaneCacheMetrics {
            entries: state.entries.len() as u64,
            bytes: state.bytes as u64,
            max_bytes: state.budget as u64,
            ..state.metrics
        }
    }
}

impl State {
    fn evict_to(&mut self, budget: usize) {
        while self.bytes > budget {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some((entry, _)) = self.entries.remove(&oldest) {
                self.bytes -= entry.bytes;
                self.metrics.evictions += 1;
            }
        }
    }
}

fn entry_overhead(key: &LaneCacheKey) -> usize {
    size_of::<CachedLanes>() + size_of::<LaneCacheKey>() + key.proof.len() + 64
}

fn validity_bytes(validity: &LaneValidity) -> usize {
    match validity {
        LaneValidity::AllValid => 0,
        LaneValidity::Flags(flags) => flags.len(),
        LaneValidity::Words(words) => words.len() * size_of::<u64>(),
    }
}

fn lanes_bytes(lanes: &RawLanes) -> usize {
    lane_slice_bytes(lanes, 0, lanes.len())
}

fn lane_slice_bytes(lanes: &RawLanes, start: usize, end: usize) -> usize {
    let rows = end - start;
    size_of::<RawLanes>()
        + match lanes {
            RawLanes::I64 { validity, .. } => rows * size_of::<i64>() + flags(validity, rows),
            RawLanes::F64 { validity, .. } => rows * size_of::<f64>() + flags(validity, rows),
            RawLanes::Bool { validity, .. } => rows + flags(validity, rows),
            RawLanes::Utf8 {
                offsets, validity, ..
            } => {
                offsets[end] - offsets[start]
                    + (rows + 1) * size_of::<usize>()
                    + flags(validity, rows)
            }
            RawLanes::Values(values) => values[start..end]
                .iter()
                .map(|value| size_of::<Value>() + value_heap_bytes(value))
                .sum(),
        }
}

fn flags(validity: &LaneValidity, rows: usize) -> usize {
    if validity_bytes(validity) == 0 {
        0
    } else {
        rows
    }
}

fn value_heap_bytes(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        _ => 0,
    }
}

fn validity_flags(validity: &LaneValidity, len: usize) -> Option<Vec<bool>> {
    match validity {
        LaneValidity::AllValid => None,
        LaneValidity::Flags(flags) => Some(flags.clone()),
        LaneValidity::Words(words) => Some(
            (0..len)
                .map(|lane| words[lane / 64] & (1 << (lane % 64)) != 0)
                .collect(),
        ),
    }
}

fn slice_validity(validity: &LaneValidity, len: usize, start: usize, end: usize) -> LaneValidity {
    validity_flags(validity, len).map_or(LaneValidity::AllValid, |flags| {
        LaneValidity::Flags(flags[start..end].to_vec())
    })
}

/// Rows `start..end` of `lanes`, in the same carrier.
pub(super) fn slice_lanes(lanes: &RawLanes, start: usize, end: usize) -> RawLanes {
    let len = lanes.len();
    match lanes {
        RawLanes::I64 { values, validity } => RawLanes::I64 {
            values: values[start..end].to_vec(),
            validity: slice_validity(validity, len, start, end),
        },
        RawLanes::F64 { values, validity } => RawLanes::F64 {
            values: values[start..end].to_vec(),
            validity: slice_validity(validity, len, start, end),
        },
        RawLanes::Bool { values, validity } => RawLanes::Bool {
            values: values[start..end].to_vec(),
            validity: slice_validity(validity, len, start, end),
        },
        RawLanes::Utf8 {
            bytes,
            offsets,
            validity,
        } => {
            let base = offsets[start];
            RawLanes::Utf8 {
                bytes: bytes[base..offsets[end]].to_owned(),
                offsets: offsets[start..=end]
                    .iter()
                    .map(|offset| offset - base)
                    .collect(),
                validity: slice_validity(validity, len, start, end),
            }
        }
        RawLanes::Values(values) => RawLanes::Values(values[start..end].to_vec()),
    }
}

fn empty_like(lanes: &RawLanes) -> RawLanes {
    slice_lanes(lanes, 0, 0)
}

fn append_validity(
    target: &mut LaneValidity,
    target_len: usize,
    extra: &LaneValidity,
    extra_len: usize,
) {
    if matches!(
        (&*target, extra),
        (LaneValidity::AllValid, LaneValidity::AllValid)
    ) {
        return;
    }
    let mut flags = validity_flags(target, target_len).unwrap_or_else(|| vec![true; target_len]);
    flags.extend(validity_flags(extra, extra_len).unwrap_or_else(|| vec![true; extra_len]));
    *target = LaneValidity::Flags(flags);
}

/// Appends `extra` to `target`; `false` when their carriers differ.
pub(super) fn append_lanes(target: &mut RawLanes, extra: &RawLanes) -> bool {
    let (target_len, extra_len) = (target.len(), extra.len());
    match (target, extra) {
        (
            RawLanes::I64 { values, validity },
            RawLanes::I64 {
                values: more,
                validity: more_validity,
            },
        ) => {
            values.extend_from_slice(more);
            append_validity(validity, target_len, more_validity, extra_len);
        }
        (
            RawLanes::F64 { values, validity },
            RawLanes::F64 {
                values: more,
                validity: more_validity,
            },
        ) => {
            values.extend_from_slice(more);
            append_validity(validity, target_len, more_validity, extra_len);
        }
        (
            RawLanes::Bool { values, validity },
            RawLanes::Bool {
                values: more,
                validity: more_validity,
            },
        ) => {
            values.extend_from_slice(more);
            append_validity(validity, target_len, more_validity, extra_len);
        }
        (
            RawLanes::Utf8 {
                bytes,
                offsets,
                validity,
            },
            RawLanes::Utf8 {
                bytes: more,
                offsets: more_offsets,
                validity: more_validity,
            },
        ) => {
            let base = bytes.len();
            if offsets.is_empty() {
                offsets.push(0);
            }
            bytes.push_str(more);
            offsets.extend(more_offsets.iter().skip(1).map(|offset| base + offset));
            append_validity(validity, target_len, more_validity, extra_len);
        }
        (RawLanes::Values(values), RawLanes::Values(more)) => values.extend_from_slice(more),
        _ => return false,
    }
    true
}

#[cfg(test)]
#[path = "lane_cache_tests.rs"]
mod tests;
