//! Raw heap rows read by point lookups, kept across statements.
//!
//! An entry holds the bytes one snapshot read for one row key, tagged with the
//! publication epoch whose committed heap that snapshot held. It serves
//! another snapshot with a known epoch only while the row's relation has not
//! changed after the older of the two epochs, so both snapshots read the same
//! bytes: the rule the decoded-lane cache uses (`lane_cache.rs`), applied per
//! row. See `publication/change_epochs.rs` for how changes are recorded.
//!
//! Entries live in two generations bounded by one byte budget. Fills go to the
//! current generation; once it holds half the budget, the previous generation
//! is dropped and the current one becomes previous. A hit in the previous
//! generation moves back to the current one, so rows read repeatedly stay.

use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::Mutex;

use super::publication::ChangeEpochs;
use super::{AdapterTransaction, CassieError, Midge};

/// The default byte budget for cached rows.
pub const DEFAULT_ROW_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// The index probe cache's share of the row cache budget.
pub(super) const fn index_probe_budget(row_cache_bytes: usize) -> usize {
    row_cache_bytes / 4
}

/// Bookkeeping charged per entry beyond its key and row bytes.
const ENTRY_OVERHEAD: usize = 96;

type Hasher = foldhash::fast::RandomState;

/// Rows of one family, by heap row key. A family is identified by its change
/// tracker, which lives as long as the process.
type FamilyRows = HashMap<Box<[u8]>, Entry, Hasher>;

#[derive(Debug)]
struct Entry {
    relation: u64,
    epoch: u64,
    row: Bytes,
}

fn entry_bytes(key: &[u8], row: &[u8]) -> usize {
    key.len() + row.len() + ENTRY_OVERHEAD
}

/// Cache activity counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct RowCacheMetrics {
    pub hits: u64,
    pub misses: u64,
    pub fills: u64,
    pub evictions: u64,
    pub invalidations: u64,
    pub bytes: u64,
    pub max_bytes: u64,
}

#[derive(Debug)]
pub(super) struct RowCache {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct Generation {
    families: HashMap<usize, FamilyRows, Hasher>,
    entries: usize,
    bytes: usize,
}

impl Generation {
    fn get(&self, family: usize, key: &[u8]) -> Option<&Entry> {
        self.families.get(&family)?.get(key)
    }

    fn remove(&mut self, family: usize, key: &[u8]) -> Option<(Box<[u8]>, Entry)> {
        let (key, entry) = self.families.get_mut(&family)?.remove_entry(key)?;
        self.entries -= 1;
        self.bytes -= entry_bytes(&key, &entry.row);
        Some((key, entry))
    }

    fn insert(&mut self, family: usize, key: Box<[u8]>, entry: Entry) {
        self.entries += 1;
        self.bytes += entry_bytes(&key, &entry.row);
        let rows = self.families.entry(family).or_default();
        if let Some((key, previous)) = rows.remove_entry(&key) {
            self.entries -= 1;
            self.bytes -= entry_bytes(&key, &previous.row);
        }
        rows.insert(key, entry);
    }
}

#[derive(Debug)]
struct State {
    budget: usize,
    current: Generation,
    previous: Generation,
    metrics: RowCacheMetrics,
}

impl Default for RowCache {
    fn default() -> Self {
        Self::new(DEFAULT_ROW_CACHE_MAX_BYTES)
    }
}

impl RowCache {
    pub(super) fn new(budget: usize) -> Self {
        Self {
            state: Mutex::new(State {
                budget,
                current: Generation::default(),
                previous: Generation::default(),
                metrics: RowCacheMetrics::default(),
            }),
        }
    }

    /// Sets the byte budget, dropping every entry; zero disables the cache.
    pub(super) fn set_budget(&self, budget: usize) {
        let mut state = self.state.lock();
        state.budget = budget;
        let dropped = state.current.entries + state.previous.entries;
        state.current = Generation::default();
        state.previous = Generation::default();
        state.metrics.evictions += dropped as u64;
    }

    pub(super) fn metrics(&self) -> RowCacheMetrics {
        let state = self.state.lock();
        RowCacheMetrics {
            bytes: (state.current.bytes + state.previous.bytes) as u64,
            max_bytes: state.budget as u64,
            ..state.metrics
        }
    }

    /// The row a snapshot at `epoch` reads for `key`, when an entry holds it.
    pub(super) fn lookup(
        &self,
        epochs: &Arc<ChangeEpochs>,
        relation: u64,
        key: &[u8],
        epoch: u64,
    ) -> Option<Bytes> {
        let family = Arc::as_ptr(epochs) as usize;
        let mut state = self.state.lock();
        if state.budget == 0 {
            return None;
        }
        let (held, promoted) = if let Some(entry) = state.current.get(family, key) {
            (entry, false)
        } else if let Some(entry) = state.previous.get(family, key) {
            (entry, true)
        } else {
            state.metrics.misses += 1;
            return None;
        };
        // The entry was filled before this check, so every change at or before
        // its epoch is already recorded.
        let valid =
            held.relation == relation && epochs.unchanged_since(relation, held.epoch.min(epoch));
        let row = valid.then(|| held.row.clone());
        if !valid || promoted {
            let generation = if promoted {
                &mut state.previous
            } else {
                &mut state.current
            };
            let removed = generation.remove(family, key);
            if let (true, Some((key, entry))) = (valid, removed) {
                state.insert(family, key, entry);
            }
        }
        if valid {
            state.metrics.hits += 1;
        } else {
            state.metrics.invalidations += 1;
            state.metrics.misses += 1;
        }
        row
    }

    /// Records the row a snapshot at `epoch` read for `key`. A row already
    /// held from a newer snapshot stays.
    pub(super) fn fill(
        &self,
        epochs: &Arc<ChangeEpochs>,
        relation: u64,
        key: &[u8],
        epoch: u64,
        row: &[u8],
    ) {
        let family = Arc::as_ptr(epochs) as usize;
        let mut state = self.state.lock();
        if entry_bytes(key, row) > state.budget / 2 {
            return;
        }
        let held = state
            .current
            .get(family, key)
            .or_else(|| state.previous.get(family, key))
            .map(|held| held.epoch);
        if held.is_some_and(|held| held >= epoch) {
            return;
        }
        state.previous.remove(family, key);
        let entry = Entry {
            relation,
            epoch,
            row: Bytes::copy_from_slice(row),
        };
        state.insert(family, key.into(), entry);
        state.metrics.fills += 1;
    }
}

impl State {
    /// Inserts into the current generation, retiring the previous one when
    /// the current one reaches half the budget.
    fn insert(&mut self, family: usize, key: Box<[u8]>, entry: Entry) {
        if self.current.bytes + entry_bytes(&key, &entry.row) > self.budget / 2 {
            let retired = std::mem::take(&mut self.previous);
            self.metrics.evictions += retired.entries as u64;
            self.previous = std::mem::take(&mut self.current);
        }
        self.current.insert(family, key, entry);
    }
}

impl Midge {
    /// Reads `key`, a row of `relation`, as `tx.get` does, through the row
    /// cache when `tx` is a read-only snapshot whose heap epoch is known.
    ///
    /// # Errors
    /// Returns the native read error.
    pub(super) fn cached_row_get(
        &self,
        tx: &AdapterTransaction,
        relation: u64,
        key: &[u8],
    ) -> Result<Option<Bytes>, CassieError> {
        let Some((epochs, epoch)) = tx.heap_snapshot() else {
            return tx.get(key).map_err(CassieError::from);
        };
        if let Some(row) = self.row_cache.lookup(epochs, relation, key, epoch) {
            return Ok(Some(row));
        }
        let row = tx.get(key).map_err(CassieError::from)?;
        if let Some(row) = &row {
            self.row_cache.fill(epochs, relation, key, epoch, row);
        }
        Ok(row)
    }

    /// Sets the row cache byte budget, and a quarter of it for index probe
    /// results; zero disables both.
    pub fn configure_row_cache_budget(&self, bytes: usize) {
        self.row_cache.set_budget(bytes);
        self.index_probe_cache.set_budget(index_probe_budget(bytes));
    }

    /// Row cache activity and residency.
    #[must_use]
    pub fn row_cache_metrics(&self) -> RowCacheMetrics {
        self.row_cache.metrics()
    }

    /// Index probe cache activity and residency.
    #[must_use]
    pub fn index_probe_cache_metrics(&self) -> RowCacheMetrics {
        self.index_probe_cache.metrics()
    }
}

#[cfg(test)]
#[path = "row_cache_tests.rs"]
mod tests;
