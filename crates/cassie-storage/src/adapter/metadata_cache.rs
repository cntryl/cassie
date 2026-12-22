//! Decoded catalog metadata shared by snapshots at one publication epoch.
//!
//! Every commit published for a database family advances the family's epoch,
//! and a native writable handle stops the family from reporting epochs (see
//! `publication/change_epochs.rs`). Two read-only snapshots that report the
//! same epoch therefore hold the same committed family state, so a metadata
//! key decodes alike in both. Each family keeps the decodes of its latest
//! epoch: an entry serves only a snapshot at exactly that epoch, and a read at
//! a newer epoch replaces them all. Snapshots without an epoch read and decode
//! as before.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

use super::schema_cleanup::guard_decode::{self, Decoded};
use super::{AdapterTransaction, CassieError, StorageRequestContext};

/// Entries and stored bytes kept for one epoch; a full cache takes no more
/// until the next one.
const MAX_ENTRIES: usize = 4096;
const MAX_RAW_BYTES: usize = 8 * 1024 * 1024;

type Hasher = foldhash::fast::RandomState;

/// Keeps [`read_owned`] values apart from [`read_shared`] values of one type.
struct Owned<T>(std::marker::PhantomData<T>);

struct Cached {
    /// Length of the stored bytes, which sizes the decode's reservation.
    raw_len: usize,
    value: Arc<dyn Any + Send + Sync>,
}

#[derive(Default)]
struct State {
    epoch: u64,
    entries: HashMap<TypeId, HashMap<Box<[u8]>, Cached, Hasher>, Hasher>,
    len: usize,
    raw_bytes: usize,
    metrics: MetadataCacheMetrics,
}

/// Cache activity counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(in crate::adapter) struct MetadataCacheMetrics {
    pub(in crate::adapter) hits: u64,
    pub(in crate::adapter) fills: u64,
}

/// One family's decoded metadata at its latest observed epoch.
#[derive(Default)]
pub(in crate::adapter) struct MetadataCache {
    state: Mutex<State>,
}

impl std::fmt::Debug for MetadataCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.state.lock();
        formatter
            .debug_struct("MetadataCache")
            .field("epoch", &state.epoch)
            .field("entries", &state.len)
            .field("metrics", &state.metrics)
            .finish()
    }
}

impl MetadataCache {
    #[cfg(test)]
    pub(in crate::adapter) fn metrics(&self) -> MetadataCacheMetrics {
        self.state.lock().metrics
    }

    fn lookup<T: Send + Sync + 'static>(
        &self,
        kind: TypeId,
        epoch: u64,
        key: &[u8],
    ) -> Option<(usize, Arc<T>)> {
        let mut state = self.state.lock();
        if state.epoch != epoch {
            return None;
        }
        let cached = state.entries.get(&kind)?.get(key)?;
        let found = (
            cached.raw_len,
            Arc::clone(&cached.value).downcast::<T>().ok()?,
        );
        state.metrics.hits += 1;
        Some(found)
    }

    fn fill(&self, kind: TypeId, epoch: u64, key: &[u8], cached: Cached) {
        let mut state = self.state.lock();
        if epoch < state.epoch {
            return;
        }
        if epoch > state.epoch {
            state.epoch = epoch;
            state.entries.clear();
            state.len = 0;
            state.raw_bytes = 0;
        }
        let raw_bytes = state.raw_bytes + cached.raw_len;
        if state.len >= MAX_ENTRIES || raw_bytes > MAX_RAW_BYTES {
            return;
        }
        let entries = state.entries.entry(kind).or_default();
        if entries.contains_key(key) {
            return;
        }
        entries.insert(key.into(), cached);
        state.len += 1;
        state.raw_bytes = raw_bytes;
        state.metrics.fills += 1;
    }
}

/// Reads and decodes the metadata at `key` as [`guard_decode::decode_shared`]
/// does, reserving the same bytes, through the family's cache when `tx` is a
/// read-only snapshot at a known epoch.
///
/// # Errors
/// Returns a storage, decode or request-control error.
pub(in crate::adapter) fn read_shared<T>(
    tx: &AdapterTransaction,
    key: &[u8],
    controls: Option<&StorageRequestContext<'_>>,
    label: &str,
) -> Result<Option<Decoded<Arc<T>>>, CassieError>
where
    T: serde::de::DeserializeOwned + Send + Sync + 'static,
{
    let kind = TypeId::of::<T>();
    let snapshot = tx.exact_snapshot();
    if let Some((epochs, epoch)) = snapshot {
        if let Some((raw_len, value)) = epochs.metadata.lookup::<T>(kind, epoch, key) {
            return guard_decode::shared_hit(value, raw_len, controls).map(Some);
        }
    }
    let Some(raw) = tx.get(key).map_err(CassieError::from)? else {
        return Ok(None);
    };
    let decoded = guard_decode::decode_shared::<T>(&raw, controls, label)?;
    if let Some((epochs, epoch)) = snapshot {
        if raw.len() <= guard_decode::SHARED_DECODE_MAX_BYTES {
            let value: Arc<dyn Any + Send + Sync> = decoded.value.clone();
            let cached = Cached {
                raw_len: raw.len(),
                value,
            };
            epochs.metadata.fill(kind, epoch, key, cached);
        }
    }
    Ok(Some(decoded))
}

/// Reads the metadata at `key` and decodes it with `parse` as
/// [`guard_decode::decode_owned`] does, through the family's cache when `tx`
/// is a read-only snapshot at a known epoch. `parse` must be a pure function
/// of the bytes, and every caller for one `T` must parse alike.
///
/// # Errors
/// Returns a storage error or `parse`'s error.
pub(in crate::adapter) fn read_owned<T>(
    tx: &AdapterTransaction,
    key: &[u8],
    parse: impl FnOnce(&[u8]) -> Result<T, CassieError>,
) -> Result<Option<T>, CassieError>
where
    T: Clone + Send + Sync + 'static,
{
    let kind = TypeId::of::<Owned<T>>();
    let snapshot = tx.exact_snapshot();
    if let Some((epochs, epoch)) = snapshot {
        if let Some((_, value)) = epochs.metadata.lookup::<T>(kind, epoch, key) {
            return Ok(Some((*value).clone()));
        }
    }
    let Some(raw) = tx.get(key).map_err(CassieError::from)? else {
        return Ok(None);
    };
    let value = guard_decode::decode_owned(&raw, parse)?;
    if let Some((epochs, epoch)) = snapshot {
        if raw.len() <= guard_decode::SHARED_DECODE_MAX_BYTES {
            let cached = Cached {
                raw_len: raw.len(),
                value: Arc::new(value.clone()),
            };
            epochs.metadata.fill(kind, epoch, key, cached);
        }
    }
    Ok(Some(value))
}

#[cfg(test)]
#[path = "metadata_cache_tests.rs"]
mod tests;
