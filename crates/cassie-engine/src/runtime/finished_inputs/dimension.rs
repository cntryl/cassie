use super::{Arc, Entry, FinishedInputs, Mutex, QueryExecutionControls, RequestMemory};
use super::{RequestMemoryExposure, RequestMemoryReservation, TypedBatch, Version};
use crate::runtime::RuntimeState;
use crate::types::{ColumnName, DataType};
use cassie_runtime::controls::memory_budget_error;
use cassie_runtime::CassieError;
use std::mem::size_of;
use std::sync::atomic::Ordering;

pub(super) const MAX_PAGES: usize = 4;
const PAGE_ROWS: usize = 256;

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct PageCharge {
    raw: usize,
    columns: usize,
}

impl PageCharge {
    pub(super) fn of(batch: &TypedBatch, raw: usize) -> Self {
        Self {
            raw,
            columns: batch.retained_column_bytes(raw),
        }
    }
}

impl Entry {
    pub(super) fn page(&self, index: usize) -> Option<&TypedBatch> {
        if index == 0 {
            Some(&self.batch)
        } else {
            self.tail.get(index - 1)
        }
    }
}

/// Holds one physical owner and only the local charges of live pages.
pub(crate) struct DimensionInput {
    entry: Arc<Entry>,
    exposure: [Option<RequestMemoryExposure>; MAX_PAGES],
}

impl DimensionInput {
    pub(crate) fn page(
        &mut self,
        index: usize,
        controls: &QueryExecutionControls,
    ) -> Result<Option<&TypedBatch>, CassieError> {
        controls.check_interruption()?;
        let Some(page) = self.entry.page(index) else {
            return Ok(None);
        };
        if index != 0 {
            self.exposure[index] = controls
                .request_memory()
                .reserve_page_exposure(&self.entry.descriptor, self.entry.charges[index].raw)
                .map_err(memory_budget_error)?;
        }
        Ok(Some(page))
    }

    pub(crate) fn finish_page(&mut self, index: usize, survives: bool) {
        if survives {
            self.exposure[index]
                .as_mut()
                .expect("page exposure")
                .shrink_to(self.entry.charges[index].columns);
        } else {
            self.exposure[index] = None;
        }
    }
}

impl FinishedInputs {
    pub(crate) fn lookup_dimension(
        &self,
        version: Version,
        schema: &[(ColumnName, DataType)],
        controls: &QueryExecutionControls,
    ) -> Result<Option<DimensionInput>, CassieError> {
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
                    && entry.charges[0].raw > 0
            })
            .cloned();
        let Some(entry) = entry else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        };
        // Check the entire possible exposure before running any predicate.
        // Each actual lease is still admitted only as its page is consumed.
        let memory = controls.request_memory();
        let total: usize = entry.charges.iter().map(|charge| charge.raw).sum();
        let Some(remaining) = memory.budget().checked_sub(memory.current_bytes()) else {
            return Ok(None);
        };
        // A multi-page reader pins the original backing even when a page
        // contributes no rows. Include those pins in the shared headroom
        // check before any predicate can run. Mandatory leases still decide.
        if total > entry.resident.bytes()
            || total > remaining
            || (!entry.tail.is_empty() && !memory.has_headroom(remaining))
        {
            return Ok(None);
        }
        let Ok(Some(first)) =
            memory.reserve_shared_exposure_bytes(&entry.descriptor, entry.charges[0].raw)
        else {
            return Ok(None);
        };
        self.hits.fetch_add(1, Ordering::Relaxed);
        Ok(Some(DimensionInput {
            entry,
            exposure: [Some(first), None, None, None],
        }))
    }
}

/// A live capture owns one preallocated slot. A retired handle cannot
/// reach a later owner of the same slot.
#[derive(Debug, Default)]
pub(super) struct Provisional(Mutex<Slot>);

#[derive(Debug, Default)]
struct Slot {
    token: u64,
    active: Option<Pending>,
}

#[derive(Debug)]
struct Pending {
    version: Version,
    first: Option<TypedBatch>,
    tail: Vec<TypedBatch>,
    charges: [PageCharge; MAX_PAGES],
    descriptor: RequestMemoryReservation,
    resident: RequestMemoryReservation,
}

pub(crate) struct DimensionCapture<'a> {
    cache: &'a FinishedInputs,
    slot: &'a Provisional,
    token: u64,
}

impl RuntimeState {
    pub(crate) fn capture_dimension<'a>(
        self: &'a Arc<Self>,
        version: Version,
        controls: &QueryExecutionControls,
    ) -> Option<DimensionCapture<'a>> {
        let cache = &self.finished_inputs;
        let memory = controls.request_memory();
        let bytes = size_of::<Entry>() + 2 * size_of::<usize>();
        let descriptor = memory.reserve_optional(bytes)?;
        let resident = cache.capacity.reserve(bytes).ok()?;
        let runtime = Arc::downgrade(self);
        memory.install_optional_reclaimer(move |local| {
            runtime
                .upgrade()
                .is_some_and(|state| state.finished_inputs.reclaim(Some(local)))
        });
        for slot in &cache.provisional {
            let Ok(mut state) = slot.0.try_lock() else {
                continue;
            };
            if state.active.is_some() {
                continue;
            }
            state.token = state.token.checked_add(1)?;
            state.active = Some(Pending {
                version,
                first: None,
                tail: Vec::new(),
                charges: [PageCharge::default(); MAX_PAGES],
                descriptor,
                resident,
            });
            return Some(DimensionCapture {
                cache,
                slot,
                token: state.token,
            });
        }
        None
    }
}

impl Provisional {
    pub(super) fn retire(&self, local: Option<&RequestMemory>) -> bool {
        let Ok(mut state) = self.0.try_lock() else {
            return false;
        };
        if local.is_some_and(|memory| {
            state
                .active
                .as_ref()
                .is_some_and(|owner| !owner.descriptor.belongs_to(memory))
        }) {
            return false;
        }
        state.active.take().is_some()
    }
}

impl Drop for DimensionCapture<'_> {
    fn drop(&mut self) {
        let mut slot = self.slot.0.lock().expect("pending dimension");
        if slot.token == self.token {
            slot.active = None;
        }
    }
}

impl DimensionCapture<'_> {
    /// A declined append permanently abandons the complete candidate.
    pub(crate) fn append(&mut self, batch: &TypedBatch, controls: &QueryExecutionControls) -> bool {
        let Some((bytes, spare)) = batch.finished_bytes(controls) else {
            return false;
        };
        let mut slot = self.slot.0.lock().expect("pending dimension");
        if slot.token != self.token {
            return false;
        }
        let Some(pending) = slot.active.as_mut() else {
            return false;
        };
        let index = usize::from(pending.first.is_some()) + pending.tail.len();
        if index == MAX_PAGES || batch.len() == 0 || batch.len() > PAGE_ROWS {
            return false;
        }
        let directory = if index == 1 {
            (MAX_PAGES - 1) * size_of::<TypedBatch>()
        } else {
            0
        };
        let Some(descriptor) = spare.checked_add(directory) else {
            return false;
        };
        let Some(total) = bytes.checked_add(descriptor) else {
            return false;
        };
        let Some(lease) = controls.request_memory().reserve_optional(descriptor) else {
            return false;
        };
        if pending.resident.try_grow(total).is_err() {
            return false;
        }
        pending.descriptor.absorb(lease);
        if index == 1
            && (pending.tail.try_reserve_exact(MAX_PAGES - 1).is_err()
                || pending.tail.capacity() != MAX_PAGES - 1)
        {
            return false;
        }
        pending.charges[index] = PageCharge::of(batch, bytes);
        if index == 0 {
            pending.first = Some(batch.clone());
        } else {
            pending.tail.push(batch.clone());
        }
        true
    }

    pub(crate) fn publish(&self) {
        let mut slot = self.slot.0.lock().expect("pending dimension");
        if slot.token != self.token {
            return;
        }
        let Some(pending) = slot.active.take() else {
            return;
        };
        drop(slot);
        let Some(batch) = pending.first else {
            return;
        };
        self.cache.publish(&Arc::new(Entry {
            version: pending.version,
            batch,
            tail: pending.tail,
            charges: pending.charges,
            descriptor: pending.descriptor,
            resident: pending.resident,
        }));
    }
}
