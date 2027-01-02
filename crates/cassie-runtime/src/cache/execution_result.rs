//! SQL result-cache ownership, admission and least-recently-used eviction.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::mem::size_of;
use std::sync::Mutex;

use cassie_core::request::accounted::retained::{add, hash_table_bytes, mul};
use cassie_core::request::RequestMemoryReservation;

use crate::result::{QueryResult, ResultControls};

use super::{ExecutionResultCacheKey, ResultVersion};

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheBypassReason {
    /// The result could not be serialized to calculate its configured size.
    Serialization,
    /// The serialized result exceeds the configured byte limit.
    OversizedEntry,
    /// The key was computed for an older schema or data epoch.
    StaleEpoch,
    /// Optional key or directory ownership could not be admitted.
    MemoryBudget,
}

impl CacheBypassReason {
    /// The stable metric label for this bypass reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Serialization => "serialization",
            Self::OversizedEntry => "oversized_entry",
            Self::StaleEpoch => "stale_epoch",
            Self::MemoryBudget => "memory_budget",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CacheSettings {
    /// Whether result caching is enabled for this runtime.
    pub enabled: bool,
    /// Maximum number of resident result keys.
    pub max_entries: usize,
    /// Maximum serialized bytes retained across results.
    pub max_bytes: usize,
}

/// Metrics reported to the engine for one cache insertion attempt.
#[derive(Debug, Clone, Copy, Default)]
pub struct CacheStoreOutcome {
    bypass_reason: Option<CacheBypassReason>,
    evictions: u64,
}

impl CacheStoreOutcome {
    const fn bypass(reason: CacheBypassReason) -> Self {
        Self {
            bypass_reason: Some(reason),
            evictions: 0,
        }
    }

    const fn evicted(evictions: u64) -> Self {
        Self {
            bypass_reason: None,
            evictions,
        }
    }

    /// The optional reason that prevented insertion.
    #[must_use]
    pub const fn bypass_reason(self) -> Option<CacheBypassReason> {
        self.bypass_reason
    }

    /// Number of entries retired by this insertion.
    #[must_use]
    pub const fn evictions(self) -> u64 {
        self.evictions
    }
}

#[derive(Debug, Default)]
struct State {
    order: VecDeque<ExecutionResultCacheKey>,
    entries: HashMap<ExecutionResultCacheKey, Entry>,
    bytes: usize,
    map_memory: Option<RequestMemoryReservation>,
    order_memory: Option<RequestMemoryReservation>,
}

#[derive(Debug)]
struct Entry {
    result: QueryResult,
    bytes: usize,
    key_memory: RequestMemoryReservation,
}

impl State {
    /// Whether a reader of newer rows already stored `key`'s statement.
    fn holds_newer_than(&self, key: &ExecutionResultCacheKey) -> bool {
        self.order.iter().any(|held| {
            held.same_statement(key)
                && held.schema_epoch == key.schema_epoch
                && key.version.is_older_than(held.version)
        })
    }

    /// Drops the older versions of `key`'s statement, so that a statement over
    /// a busy table holds one entry rather than one for each change.
    fn remove_superseded_by(&mut self, key: &ExecutionResultCacheKey) {
        self.retain(|held| !held.same_statement(key));
    }

    fn retain(&mut self, keep: impl Fn(&ExecutionResultCacheKey) -> bool) {
        let Self {
            order,
            entries,
            bytes,
            ..
        } = self;
        order.retain(|held| {
            let kept = keep(held);
            if !kept {
                if let Some(removed) = entries.remove(held) {
                    *bytes = bytes.saturating_sub(removed.bytes);
                }
            }
            kept
        });
    }
}

/// The bounded SQL result cache. Application settings, epochs and metrics stay with the engine.
#[derive(Debug, Default)]
pub struct ExecutionResultCache {
    state: Mutex<State>,
}

impl ExecutionResultCache {
    /// Shares a resident result without admitting another query view.
    ///
    /// # Panics
    /// Panics if the cache lock is poisoned.
    #[must_use]
    pub fn lookup(&self, key: &ExecutionResultCacheKey) -> Option<QueryResult> {
        let mut state = self.state.lock().expect("execution result cache");
        let result = state.entries.get(key).map(|entry| entry.result.clone());
        if result.is_some() {
            touch(&mut state.order, key);
        }
        drop(state);
        result
    }

    /// Admits a query's exposure before returning a cached result.
    ///
    /// `release_lock_before_admission` is true when shared-pressure reclamation can re-enter this
    /// cache. The result stays pinned across admission, then the lock is reacquired to touch LRU.
    ///
    /// # Errors
    /// Returns interruption or memory-admission errors without recording a successful cache hit.
    ///
    /// # Panics
    /// Panics if the cache lock is poisoned.
    pub fn lookup_with_controls<C: ResultControls>(
        &self,
        key: &ExecutionResultCacheKey,
        controls: &C,
        release_lock_before_admission: bool,
    ) -> Result<Option<QueryResult>, C::Error> {
        controls.check_interruption()?;
        let mut state = self.state.lock().expect("execution result cache");
        let Some(entry) = state.entries.get(key) else {
            drop(state);
            return Ok(None);
        };
        let result = if release_lock_before_admission {
            let result = entry.result.clone();
            drop(state);
            let result = result.try_clone_for_query(controls)?;
            state = self.state.lock().expect("execution result cache");
            result
        } else {
            entry.result.try_clone_for_query(controls)?
        };
        touch(&mut state.order, key);
        drop(state);
        Ok(Some(result))
    }

    /// Retains a result when optional key and container ownership can be admitted.
    ///
    /// # Panics
    /// Panics if the cache lock is poisoned or an epoch supplier panics.
    #[must_use]
    pub fn store<DataEpoch, SchemaEpoch>(
        &self,
        key: &ExecutionResultCacheKey,
        result: QueryResult,
        settings: CacheSettings,
        current_data_epoch: DataEpoch,
        current_schema_epoch: SchemaEpoch,
    ) -> CacheStoreOutcome
    where
        DataEpoch: FnOnce() -> u64,
        SchemaEpoch: FnOnce() -> u64,
    {
        if !settings.enabled || settings.max_entries == 0 || settings.max_bytes == 0 {
            return CacheStoreOutcome::default();
        }
        let Ok(bytes) = serialized_bytes(&result) else {
            return CacheStoreOutcome::bypass(CacheBypassReason::Serialization);
        };
        if bytes > settings.max_bytes {
            return CacheStoreOutcome::bypass(CacheBypassReason::OversizedEntry);
        }

        let mut state = self.state.lock().expect("execution result cache");
        let current = ResultVersion::Database(current_data_epoch());
        if key.version.is_older_than(current)
            || key.schema_epoch < current_schema_epoch()
            || state.holds_newer_than(key)
        {
            drop(state);
            return CacheStoreOutcome::bypass(CacheBypassReason::StaleEpoch);
        }
        if let Some(entry) = state.entries.get_mut(key) {
            let previous_bytes = entry.bytes;
            entry.result = result;
            entry.bytes = bytes;
            state.bytes = state
                .bytes
                .saturating_sub(previous_bytes)
                .saturating_add(bytes);
            touch(&mut state.order, key);
        } else {
            state.remove_superseded_by(key);
            let admission = result.admission();
            // Admit both key copies and the directory before cloning either key.
            let prepared = key_clone_bytes(key)
                .and_then(|bytes| mul(bytes, 2))
                .map_err(|_| ())
                .and_then(|bytes| admission.try_sibling(bytes).map_err(|_| ()))
                .and_then(|memory| {
                    prepare_capacity(&mut state, admission)?;
                    Ok(memory)
                });
            let Ok(key_memory) = prepared else {
                drop(state);
                return CacheStoreOutcome::bypass(CacheBypassReason::MemoryBudget);
            };
            let map_key = key.clone();
            let order_key = key.clone();
            state.entries.insert(
                map_key,
                Entry {
                    result,
                    bytes,
                    key_memory,
                },
            );
            state.order.push_back(order_key);
            state.bytes = state.bytes.saturating_add(bytes);
        }

        let mut evictions = 0;
        while state.entries.len() > settings.max_entries || state.bytes > settings.max_bytes {
            let Some(oldest) = state.order.pop_front() else {
                break;
            };
            let removed = state.entries.remove(&oldest);
            drop(oldest);
            if let Some(removed) = removed {
                state.bytes = state.bytes.saturating_sub(removed.bytes);
                drop(removed);
                evictions += 1;
            }
        }
        drop(state);
        CacheStoreOutcome::evicted(evictions)
    }

    /// Drops results that any write to the database outdates. Results of known
    /// tables stay: a lookup asks for the version of those tables it reads.
    ///
    /// # Panics
    /// Panics if the cache lock is poisoned.
    pub fn invalidate_database_versions(&self) {
        let mut state = self.state.lock().expect("execution result cache");
        state.retain(|held| matches!(held.version, ResultVersion::Tables(_)));
        if state.entries.is_empty() {
            let retired = std::mem::take(&mut *state);
            drop(retired);
        }
    }

    /// Releases all retired entries and backing capacity before unlocking the cache.
    ///
    /// # Panics
    /// Panics if the cache lock is poisoned.
    pub fn invalidate(&self) {
        let mut state = self.state.lock().expect("execution result cache");
        let retired = std::mem::take(&mut *state);
        drop(retired);
    }

    /// Nonblocking optional-owner reclamation for the shared query-memory callback.
    #[must_use]
    pub fn try_reclaim(&self) -> bool {
        let Ok(mut state) = self.state.try_lock() else {
            return false;
        };
        if state.entries.is_empty() && state.map_memory.is_none() && state.order_memory.is_none() {
            return false;
        }
        let retired = std::mem::take(&mut *state);
        drop(state);
        drop(retired);
        true
    }

    /// The entry count and serialized payload bytes reported by the engine.
    ///
    /// # Panics
    /// Panics if the cache lock is poisoned.
    #[must_use]
    pub fn size(&self) -> (usize, usize) {
        let state = self.state.lock().expect("execution result cache");
        (state.entries.len(), state.bytes)
    }

    /// Actual retained payload, key and directory ownership, counting shared allocations once.
    ///
    /// # Panics
    /// Panics if the cache lock is poisoned.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        let state = self.state.lock().expect("execution result cache");
        let capacity = state
            .map_memory
            .as_ref()
            .map_or(0, RequestMemoryReservation::bytes)
            .saturating_add(
                state
                    .order_memory
                    .as_ref()
                    .map_or(0, RequestMemoryReservation::bytes),
            );
        state
            .entries
            .values()
            .enumerate()
            .fold(capacity, |bytes, (index, entry)| {
                let unique = !state
                    .entries
                    .values()
                    .take(index)
                    .any(|previous| previous.result.shares_storage(&entry.result));
                let unique_exposure = !state
                    .entries
                    .values()
                    .take(index)
                    .any(|previous| previous.result.shares_exposure(&entry.result));
                bytes
                    .saturating_add(entry.key_memory.bytes())
                    .saturating_add(if unique {
                        entry.result.retained_bytes()
                    } else {
                        0
                    })
                    .saturating_add(if unique_exposure {
                        entry.result.exposure_storage_bytes()
                    } else {
                        0
                    })
            })
    }

    #[cfg(test)]
    fn capacities(&self) -> (usize, usize) {
        let state = self.state.lock().expect("execution result cache");
        (state.entries.capacity(), state.order.capacity())
    }
}

fn touch(order: &mut VecDeque<ExecutionResultCacheKey>, key: &ExecutionResultCacheKey) {
    if order.back() == Some(key) {
        return;
    }
    if let Some(position) = order.iter().position(|entry| entry == key) {
        let owned = order.remove(position).expect("located cache key");
        order.push_back(owned);
    }
}

fn key_clone_bytes(
    key: &ExecutionResultCacheKey,
) -> Result<usize, cassie_core::request::accounted::AccountingError> {
    let strings = add(
        key.user.capacity(),
        key.database.as_ref().map_or(0, String::capacity),
    )?;
    let strings = add(
        strings,
        key.temporary_schema.as_ref().map_or(0, String::capacity),
    )?;
    key.search_path.iter().try_fold(
        add(
            strings,
            mul(key.search_path.capacity(), size_of::<String>())?,
        )?,
        |bytes, value| add(bytes, value.capacity()),
    )
}

fn prepare_capacity(state: &mut State, admission: &RequestMemoryReservation) -> Result<(), ()> {
    let needed = add(state.entries.len(), 1).map_err(|_| ())?;
    if needed <= state.entries.capacity() && needed <= state.order.capacity() {
        return Ok(());
    }
    let capacity = needed.max(4).checked_next_power_of_two().ok_or(())?;
    let map_bytes =
        hash_table_bytes::<(ExecutionResultCacheKey, Entry)>(capacity).map_err(|_| ())?;
    let map_memory = admission.try_sibling(map_bytes).map_err(|_| ())?;
    let order_bytes = mul(capacity, size_of::<ExecutionResultCacheKey>()).map_err(|_| ())?;
    let order_memory = admission.try_sibling(order_bytes).map_err(|_| ())?;
    let mut entries = HashMap::new();
    let mut order = VecDeque::new();
    entries.try_reserve(capacity).map_err(|_| ())?;
    order.try_reserve_exact(capacity).map_err(|_| ())?;
    if hash_table_bytes::<(ExecutionResultCacheKey, Entry)>(entries.capacity()).map_err(|_| ())?
        > map_bytes
        || order.capacity() > capacity
    {
        return Err(());
    }
    entries.extend(state.entries.drain());
    order.extend(state.order.drain(..));
    drop(std::mem::replace(&mut state.entries, entries));
    drop(std::mem::replace(&mut state.order, order));
    state.map_memory = Some(map_memory);
    state.order_memory = Some(order_memory);
    Ok(())
}

fn serialized_bytes(result: &QueryResult) -> Result<usize, serde_json::Error> {
    let mut counter = CountingWriter { bytes: 0 };
    serde_json::to_writer(&mut counter, result)?;
    Ok(counter.bytes)
}

struct CountingWriter {
    bytes: usize,
}

impl Write for CountingWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes = self
            .bytes
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("cache serialized length overflow"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
