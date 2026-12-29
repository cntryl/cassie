//! Immutable, unfiltered typed input shared by statements. The original
//! physical leases stay with the batch. The independent cap is a residency
//! limit, not a second charge to the shared query pool.

#[cfg(any(test, feature = "replay-benchmark-observation"))]
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cassie_core::request::{RequestMemory, RequestMemoryExposure, RequestMemoryReservation};
#[cfg(any(test, feature = "replay-benchmark-observation"))]
use cassie_runtime::controls::memory_budget_error;
use cassie_runtime::controls::QueryExecutionControls;
#[cfg(any(test, feature = "replay-benchmark-observation"))]
use cassie_runtime::CassieError;

use crate::config::CassieRuntimeLimits;
use crate::executor::typed_batch::TypedBatch;
#[cfg(any(test, feature = "replay-benchmark-observation"))]
use crate::types::{ColumnName, DataType};

mod dimension;
#[cfg(any(test, feature = "replay-benchmark-observation"))]
pub(crate) mod partials;
pub(crate) use dimension::{DimensionCapture, DimensionInput};
use dimension::{PageCharge, Provisional, MAX_PAGES};

/// Family, physical relation, row schema revision and snapshot-visible version.
type Version = (u32, u64, u32, u64);
const SLOTS: usize = 16;

#[derive(Debug)]
struct Entry {
    version: Version,
    batch: TypedBatch,
    tail: Vec<TypedBatch>,
    charges: [PageCharge; MAX_PAGES],
    descriptor: RequestMemoryReservation,
    resident: RequestMemoryReservation,
}

/// A probe must hold the entry until its qualified views are dropped.
#[cfg(any(test, feature = "replay-benchmark-observation"))]
pub(crate) struct InputView {
    entry: Arc<Entry>,
    _exposure: Option<RequestMemoryExposure>,
}

#[cfg(any(test, feature = "replay-benchmark-observation"))]
impl InputView {
    pub(crate) fn page(&self, index: usize) -> Option<&TypedBatch> {
        self.entry.page(index)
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
    pub(crate) partials: partials::Partials,
    #[cfg(any(test, feature = "replay-benchmark-observation"))]
    diagnostic: std::sync::atomic::AtomicBool,
    entries: Mutex<Entries>,
    provisional: [Provisional; SLOTS],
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
            partials: partials::Partials::default(),
            #[cfg(any(test, feature = "replay-benchmark-observation"))]
            diagnostic: std::sync::atomic::AtomicBool::new(false),
            entries: Mutex::default(),
            provisional: std::array::from_fn(|_| Provisional::default()),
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

    #[cfg(test)]
    pub(crate) fn lookup(
        &self,
        version: Version,
        schema: &[(ColumnName, DataType)],
        controls: &QueryExecutionControls,
    ) -> Result<Option<InputView>, CassieError> {
        self.lookup_bounded(version, schema, controls, None)
    }

    #[cfg(any(test, feature = "replay-benchmark-observation"))]
    pub(crate) fn lookup_bounded(
        &self,
        version: Version,
        schema: &[(ColumnName, DataType)],
        controls: &QueryExecutionControls,
        max_rows: Option<usize>,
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
                entry.version == version
                    && entry.batch.schema() == schema
                    && max_rows.map_or_else(
                        || entry.tail.is_empty(),
                        |limit| {
                            entry.batch.len() <= limit
                                && entry.tail.iter().all(|page| page.len() <= limit)
                        },
                    )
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

    #[cfg(test)]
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
        let descriptor = controls.request_memory().reserve_optional(descriptor)?;
        let mut charges = [PageCharge::default(); MAX_PAGES];
        charges[0] = PageCharge::of(batch, bytes);
        let entry = Arc::new(Entry {
            version,
            batch: batch.clone(),
            tail: Vec::new(),
            charges,
            descriptor,
            resident,
        });
        self.publish(&entry);
        Some(InputView {
            entry,
            _exposure: None,
        })
    }

    fn publish(&self, entry: &Arc<Entry>) {
        let version = entry.version;
        let batch = &entry.batch;
        let mut entries = self.entries.lock().expect("finished inputs");
        let existing = entries.slots.iter().position(|old| {
            old.as_ref().is_some_and(|old| {
                old.version.0 == version.0
                    && old.version.1 == version.1
                    && old.batch.schema() == batch.schema()
            })
        });
        if existing.is_some_and(|slot| {
            let old = entries.slots[slot].as_ref().expect("matching entry");
            old.version.3 >= version.3 && old.version.2 >= version.2
        }) {
            return;
        }
        let slot = existing.unwrap_or_else(|| {
            let next = entries.next;
            entries.next = (next + 1) % SLOTS;
            next
        });
        if entries.slots[slot].replace(Arc::clone(entry)).is_some() {
            self.evictions.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn try_reclaim(&self) -> bool {
        self.reclaim(None)
    }

    fn reclaim(&self, local: Option<&RequestMemory>) -> bool {
        let mut released = false;
        #[cfg(any(test, feature = "replay-benchmark-observation"))]
        {
            released |= self.partials.reclaim(local);
        }
        for candidate in &self.provisional {
            released |= candidate.retire(local);
        }
        let Ok(mut entries) = self.entries.try_lock() else {
            return released;
        };
        #[cfg(any(test, feature = "replay-benchmark-observation"))]
        if local.is_none() {
            released |= entries.pending.take().is_some();
        }
        for slot in &mut entries.slots {
            if local.is_some_and(|memory| {
                slot.as_ref()
                    .is_some_and(|entry| !entry.descriptor.belongs_to(memory))
            }) {
                continue;
            }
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
        let inputs = &self.runtime.finished_inputs;
        if inputs.capacity.budget() > 0 {
            self.midge.configure_lane_cache_budget(0);
            inputs.diagnostic.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(any(test, feature = "replay-benchmark-observation"))]
impl FinishedInputs {
    pub(crate) fn diagnostic_enabled(&self) -> bool {
        self.diagnostic.load(Ordering::Relaxed)
    }

    /// Claim the previous complete observation before holding any pages.
    pub(crate) fn begin_capture(
        &self,
        version: Version,
        schema: &[(ColumnName, DataType)],
        controls: &QueryExecutionControls,
    ) -> Option<Capture> {
        let mut entries = self.entries.lock().expect("finished inputs");
        let previous = entries.pending.as_ref()?;
        if previous.version != version || previous.schema != schema {
            return None;
        }
        entries.pending.take();
        drop(entries);
        let bytes = size_of::<Entry>() + 2 * size_of::<usize>();
        Some(Capture {
            version,
            pages: Vec::new(),
            resident: self.capacity.reserve(bytes).ok()?,
            descriptor: controls.request_memory().reserve(bytes).ok()?,
        })
    }

    pub(crate) fn remember(
        &self,
        version: Version,
        schema: &[(ColumnName, DataType)],
        controls: &QueryExecutionControls,
    ) -> Option<()> {
        let bytes = schema
            .len()
            .checked_mul(size_of::<(ColumnName, DataType)>())?;
        let bytes = schema.iter().try_fold(bytes, |sum, (name, _)| {
            sum.checked_add(name.len())?
                .checked_add(2 * size_of::<usize>())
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
        Some(())
    }
}

#[cfg(any(test, feature = "replay-benchmark-observation"))]
pub(crate) struct Capture {
    version: Version,
    pages: Vec<TypedBatch>,
    descriptor: RequestMemoryReservation,
    resident: RequestMemoryReservation,
}

#[cfg(any(test, feature = "replay-benchmark-observation"))]
impl Capture {
    /// A failed admission discards the whole candidate. Original batch
    /// reservations stay with the pages, including during pressure eviction.
    pub(crate) fn append(
        &mut self,
        batch: &TypedBatch,
        controls: &QueryExecutionControls,
    ) -> Option<()> {
        let (bytes, spare) = batch.finished_bytes(controls)?;
        let growth = if self.pages.len() == self.pages.capacity() {
            self.pages.len().max(1)
        } else {
            0
        };
        let descriptor = spare.checked_add(growth.checked_mul(size_of::<TypedBatch>())?)?;
        self.resident
            .try_grow(bytes.checked_add(descriptor)?)
            .ok()?;
        self.descriptor.try_grow(descriptor).ok()?;
        if growth > 0 {
            self.pages.try_reserve_exact(growth).ok()?;
            if self.pages.capacity() > self.pages.len() + growth {
                return None;
            }
        }
        self.pages.push(batch.clone());
        Some(())
    }

    pub(crate) fn publish(mut self, cache: &FinishedInputs) -> InputView {
        let batch = self.pages.remove(0);
        let entry = Arc::new(Entry {
            version: self.version,
            batch,
            tail: self.pages,
            charges: [PageCharge::default(); MAX_PAGES],
            descriptor: self.descriptor,
            resident: self.resident,
        });
        cache.publish(&entry);
        InputView {
            entry,
            _exposure: None,
        }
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
