//! Immutable, unfiltered typed input shared by statements. The original
//! physical leases stay with the batch. The independent cap is a residency
//! limit, not a second charge to the shared query pool.

use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cassie_core::request::{RequestMemory, RequestMemoryExposure, RequestMemoryReservation};
use cassie_runtime::controls::{memory_budget_error, QueryExecutionControls};
use cassie_runtime::CassieError;

use crate::config::CassieRuntimeLimits;
use crate::executor::typed_batch::TypedBatch;
use crate::types::{ColumnName, DataType};

/// Family, physical relation, row schema revision and snapshot-visible version.
type Version = (u32, u64, u32, u64);
const SLOTS: usize = 16;

#[derive(Debug)]
struct Entry {
    version: Version,
    batch: TypedBatch,
    descriptor: RequestMemoryReservation,
    resident: RequestMemoryReservation,
}

/// A probe must hold the entry until its qualified views are dropped.
pub(crate) struct InputView {
    entry: Arc<Entry>,
    _exposure: Option<RequestMemoryExposure>,
}

impl InputView {
    pub(crate) fn batch(&self) -> &TypedBatch {
        &self.entry.batch
    }
}

#[derive(Debug, Default)]
struct Entries {
    slots: [Option<Arc<Entry>>; SLOTS],
    next: usize,
    #[cfg(any(test, feature = "replay-benchmark-observation"))]
    pending: Option<Pending>,
}

#[derive(Debug)]
pub(crate) struct FinishedInputs {
    capacity: RequestMemory,
    #[cfg(any(test, feature = "replay-benchmark-observation"))]
    diagnostic: std::sync::atomic::AtomicBool,
    entries: Mutex<Entries>,
    dimension_rows: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: AtomicU64,
}

impl FinishedInputs {
    pub(super) fn new(limits: &CassieRuntimeLimits) -> Self {
        let limit = limits.shared_query_memory_budget_bytes.map_or(0, |shared| {
            (shared.get() / 8)
                .min(32 * 1024 * 1024)
                .min(limits.lane_cache_max_bytes)
        });
        Self {
            capacity: RequestMemory::new(limit),
            #[cfg(any(test, feature = "replay-benchmark-observation"))]
            diagnostic: std::sync::atomic::AtomicBool::new(false),
            entries: Mutex::default(),
            dimension_rows: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        }
    }

    pub(crate) fn record_dimension_rows(&self, rows: usize) {
        self.dimension_rows
            .fetch_add(rows as u64, Ordering::Relaxed);
    }

    pub(crate) fn lookup(
        &self,
        version: Version,
        schema: &[(ColumnName, DataType)],
        controls: &QueryExecutionControls,
    ) -> Result<Option<InputView>, CassieError> {
        self.lookup_bounded(version, schema, controls, usize::MAX)
    }

    pub(crate) fn lookup_bounded(
        &self,
        version: Version,
        schema: &[(ColumnName, DataType)],
        controls: &QueryExecutionControls,
        max_rows: usize,
    ) -> Result<Option<InputView>, CassieError> {
        controls.check_interruption()?;
        let entry = self
            .entries
            .lock()
            .expect("finished inputs")
            .slots
            .iter()
            .flatten()
            .find(|entry| {
                entry.version == version && entry.batch.schema() == schema
                    && entry.batch.len() <= max_rows
            })
            .cloned();
        let Some(entry) = entry else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        };
        let Some(exposure) = controls
            .request_memory()
            .reserve_shared_exposure_bytes(&entry.descriptor, entry.resident.bytes())
            .map_err(memory_budget_error)?
        else {
            return Ok(None);
        };
        self.hits.fetch_add(1, Ordering::Relaxed);
        Ok(Some(InputView {
            entry,
            _exposure: Some(exposure),
        }))
    }

    pub(crate) fn insert(
        &self,
        version: Version,
        batch: &TypedBatch,
        controls: &QueryExecutionControls,
    ) -> Option<InputView> {
        let (bytes, spare) = batch.finished_bytes(controls)?;
        let descriptor = spare.checked_add(size_of::<Entry>() + 2 * size_of::<usize>())?;
        let total = bytes.checked_add(descriptor)?;
        if total > self.capacity.budget() {
            return None;
        }
        let resident = self
            .capacity
            .reserve(total)
            .or_else(|_| {
                self.try_reclaim();
                self.capacity.reserve(total)
            })
            .ok()?;
        let descriptor = controls.request_memory().reserve(descriptor).ok()?;
        let entry = Arc::new(Entry {
            version,
            batch: batch.clone(),
            descriptor,
            resident,
        });
        let mut entries = self.entries.lock().expect("finished inputs");
        let existing = entries.slots.iter().position(|old| {
            old.as_ref().is_some_and(|old| {
                old.version.0 == version.0
                    && old.version.1 == version.1
                    && old.batch.schema() == batch.schema()
            })
        });
        let slot = existing.unwrap_or_else(|| {
            let next = entries.next;
            entries.next = (next + 1) % SLOTS;
            next
        });
        if entries.slots[slot].replace(Arc::clone(&entry)).is_some() {
            self.evictions.fetch_add(1, Ordering::Relaxed);
        }
        Some(InputView {
            entry,
            _exposure: None,
        })
    }

    pub(super) fn try_reclaim(&self) -> bool {
        let Ok(mut entries) = self.entries.try_lock() else {
            return false;
        };
        #[cfg(any(test, feature = "replay-benchmark-observation"))]
        let mut released = entries.pending.take().is_some();
        #[cfg(not(any(test, feature = "replay-benchmark-observation")))]
        let mut released = false;
        for slot in &mut entries.slots {
            if let Some(entry) = slot.take() {
                released |= Arc::strong_count(&entry) == 1;
                self.evictions.fetch_add(1, Ordering::Relaxed);
            }
        }
        released
    }

    pub(crate) fn metrics(&self) -> serde_json::Value {
        serde_json::json!({
            "max_bytes": self.capacity.budget(),
            "retained_bytes": self.capacity.current_bytes(),
            "peak_bytes": self.capacity.peak_bytes(),
            "dimension_rows": self.dimension_rows.load(Ordering::Relaxed),
            "hits": self.hits.load(Ordering::Relaxed),
            "misses": self.misses.load(Ordering::Relaxed),
            "evictions": self.evictions.load(Ordering::Relaxed),
        })
    }
}

#[cfg(any(test, feature = "replay-benchmark-observation"))]
#[derive(Debug)]
struct Pending {
    version: Version,
    schema: Vec<(ColumnName, DataType)>,
    _physical: RequestMemoryReservation,
    _resident: RequestMemoryReservation,
}

#[cfg(any(test, feature = "replay-benchmark-observation"))]
impl crate::Cassie {
    /// Enable the paired direct-path experiment on this diagnostic instance.
    #[doc(hidden)]
    pub fn enable_finished_heap_inputs_for_diagnostics(&self) {
        self.runtime.finished_inputs.diagnostic.store(true, Ordering::Relaxed);
    }
}

#[cfg(any(test, feature = "replay-benchmark-observation"))]
impl FinishedInputs {
    pub(crate) fn diagnostic_enabled(&self) -> bool {
        self.diagnostic.load(Ordering::Relaxed)
    }

    /// Only remember a validated complete scan. Never reserve with the
    /// entries mutex held, since shared pressure can reclaim these entries.
    pub(crate) fn observe_complete_scan(
        &self,
        version: Version,
        batch: &TypedBatch,
        controls: &QueryExecutionControls,
    ) -> Option<InputView> {
        batch.finished_bytes(controls)?;
        let schema = batch.schema();
        let repeated = {
            let mut entries = self.entries.lock().expect("finished inputs");
            let matches = entries.pending.as_ref().is_some_and(|pending| {
                pending.version == version && pending.schema == schema
            });
            if matches {
                entries.pending.take();
            }
            matches
        };
        if repeated {
            return self.insert(version, batch, controls);
        }
        let bytes = schema.len().checked_mul(size_of::<(ColumnName, DataType)>())?;
        let bytes = schema.iter().try_fold(bytes, |sum, (name, _)| {
            sum.checked_add(name.len())?.checked_add(2 * size_of::<usize>())
        })?;
        let resident = self.capacity.reserve(bytes).ok()?;
        let physical = controls.request_memory().reserve(bytes).ok()?;
        let pending = Pending {
            version,
            schema: schema.to_vec(),
            _physical: physical,
            _resident: resident,
        };
        self.entries.lock().expect("finished inputs").pending = Some(pending);
        None
    }
}

impl super::RuntimeState {
    pub(crate) fn can_retain_inputs(&self, controls: &QueryExecutionControls) -> bool {
        self.finished_inputs.capacity.budget() > 0
            && self
                .shared_query_memory
                .as_ref()
                .is_some_and(|pool| controls.request_memory().charges_pool(pool))
    }
}

#[cfg(test)]
mod tests;
