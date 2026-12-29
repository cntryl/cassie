//! Opt-in diagnostic. This single slot owns derived integer states, separate
//! from the raw page directory but subject to the same cap and reclaimer.
use super::{
    Arc, AtomicU64, FinishedInputs, Mutex, Ordering, QueryExecutionControls, RequestMemory,
    RequestMemoryExposure, RequestMemoryReservation, Version,
};
use std::mem::size_of;
use std::sync::atomic::AtomicBool;

pub(crate) const MAX_GROUPS: usize = 256;

/// Require room for the entire bounded decode before exposing the slot.
/// This is a conservative admission floor, never an extra physical charge.
/// Individual allocations retain their normal owners on the request.
pub(crate) const DECODE_HEADROOM: usize = 256 * 1024;

/// Ordinals name fields inside the exact physical row schema in each version.
/// Qualifiers, labels, and the spelling of a query never identify a state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) fact: Version,
    pub(crate) dimension: Version,
    pub(crate) probe: usize,
    pub(crate) build: usize,
    pub(crate) attribute: usize,
    pub(crate) key: usize,
    pub(crate) measure: usize,
}

#[derive(Debug, Default, Copy, Clone)]
pub(crate) struct Group {
    pub(crate) attribute: Option<i32>,
    pub(crate) key: Option<i32>,
    pub(crate) sum: Option<i64>,
    pub(crate) count: i64,
}

#[derive(Debug)]
pub(crate) struct Capture {
    identity: Identity,
    groups: Vec<Group>,
    physical: RequestMemoryReservation,
    _resident: RequestMemoryReservation,
}

#[derive(Debug, Default)]
pub(crate) struct Partials {
    enabled: AtomicBool,
    slot: Mutex<Option<Arc<Capture>>>,
    publications: AtomicU64,
    hits: AtomicU64,
}

impl crate::Cassie {
    /// Enable a separate experimental join-aggregate intermediate on this instance.
    #[doc(hidden)]
    pub fn enable_partial_groups_for_diagnostics(&self) {
        self.runtime
            .finished_inputs
            .partials
            .enabled
            .store(true, Ordering::Relaxed);
    }

    /// Bytes held by the current diagnostic partial-group slot.
    #[doc(hidden)]
    #[must_use]
    pub fn partial_group_bytes(&self) -> usize {
        self.runtime
            .finished_inputs
            .partials
            .slot
            .lock()
            .expect("partial groups")
            .as_ref()
            .map_or(0, |entry| entry.physical.bytes())
    }

    /// Retire the slot. A reader already using it keeps both leases.
    #[doc(hidden)]
    pub fn retire_partial_groups_for_diagnostics(&self) {
        self.runtime.finished_inputs.partials.reclaim(None);
    }

    /// Publications, accepted reuses and the current number of retained groups.
    #[doc(hidden)]
    #[must_use]
    pub fn partial_group_observations(&self) -> (u64, u64, usize) {
        let cache = &self.runtime.finished_inputs.partials;
        let slot = cache.slot.lock().expect("partial groups");
        (
            cache.publications.load(Ordering::Relaxed),
            cache.hits.load(Ordering::Relaxed),
            slot.as_ref().map_or(0, |entry| entry.groups.len()),
        )
    }
}

impl FinishedInputs {
    pub(crate) fn capture_groups(
        &self,
        identity: Identity,
        input: &[Group],
        controls: &QueryExecutionControls,
    ) -> Option<Capture> {
        let groups = input.len();
        if !(1..=MAX_GROUPS).contains(&groups) {
            return None;
        }
        let bytes = size_of::<Capture>() + 2 * size_of::<usize>() + std::mem::size_of_val(input);
        let resident = self.capacity.reserve_optional(bytes)?;
        let physical = controls.request_memory().reserve_optional(bytes)?;
        let mut rows = Vec::new();
        rows.try_reserve_exact(groups).ok()?;
        if rows.capacity() != groups {
            return None;
        }
        let mut count = 0_i64;
        for &row in input {
            // With at most i32::MAX signed INT contributions, every possible
            // prefix and every regrouping fits in the i64 accumulator.
            count = count.checked_add(row.count)?;
            if row.count <= 0 || count > i64::from(i32::MAX) {
                return None;
            }
            rows.push(row);
        }
        Some(Capture {
            identity,
            groups: rows,
            physical,
            _resident: resident,
        })
    }
}

impl Partials {
    pub(crate) fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub(crate) fn publish(
        &self,
        entry: Capture,
        runtime: &Arc<crate::runtime::RuntimeState>,
        controls: &QueryExecutionControls,
    ) {
        // A producer can be a dimension cache hit. In that case it has not
        // installed the local reclaimer normally provided by a cold build.
        let owner = Arc::downgrade(runtime);
        controls
            .request_memory()
            .install_optional_reclaimer(move |local| {
                owner
                    .upgrade()
                    .is_some_and(|state| state.finished_inputs.reclaim(Some(local)))
            });
        let mut slot = self.slot.lock().expect("partial groups");
        if slot.as_ref().is_some_and(|old| {
            let a = old.identity;
            let b = entry.identity;
            a.fact.0 == b.fact.0
                && a.fact.1 == b.fact.1
                && a.dimension.1 == b.dimension.1
                && (a == b
                    || a.fact.2 > b.fact.2
                    || a.fact.3 > b.fact.3
                    || a.dimension.2 > b.dimension.2
                    || a.dimension.3 > b.dimension.3)
        }) {
            return;
        }
        *slot = Some(Arc::new(entry));
        self.publications.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn lookup(
        &self,
        identity: Identity,
        controls: &QueryExecutionControls,
    ) -> Option<View> {
        let entry = self
            .slot
            .lock()
            .expect("partial groups")
            .as_ref()
            .filter(|entry| entry.identity == identity)
            .cloned()?;
        let memory = controls.request_memory();
        let available = memory.budget().checked_sub(memory.current_bytes())?;
        if entry.physical.bytes().checked_add(DECODE_HEADROOM)? > available
            || !memory.has_headroom(available)
        {
            return None;
        }
        let exposure = memory.reserve_shared_exposure(&entry.physical).ok()??;
        Some(View {
            entry,
            _exposure: exposure,
        })
    }

    pub(crate) fn record_hit(&self) {
        self.hits.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn reclaim(&self, local: Option<&RequestMemory>) -> bool {
        let Ok(mut slot) = self.slot.try_lock() else {
            return false;
        };
        if local.is_some_and(|memory| {
            slot.as_ref()
                .is_some_and(|entry| !entry.physical.belongs_to(memory))
        }) {
            return false;
        }
        slot.take()
            .is_some_and(|entry| Arc::strong_count(&entry) == 1)
    }
}

pub(crate) struct View {
    entry: Arc<Capture>,
    _exposure: RequestMemoryExposure,
}

impl View {
    pub(crate) fn groups(&self) -> &[Group] {
        &self.entry.groups
    }
}

/// Refs #1864
#[cfg(test)]
#[test]
fn should_allow_partial_exposure_only_with_room_for_the_decoded_batch() {
    // Arrange
    use crate::config::CassieRuntimeLimits;
    use crate::runtime::RuntimeState;
    use std::num::NonZeroUsize;
    use std::time::Instant;

    let runtime = Arc::new(
        RuntimeState::new(CassieRuntimeLimits {
            query_memory_budget_bytes: 1024 * 1024,
            shared_query_memory_budget_bytes: NonZeroUsize::new(4 * 1024 * 1024),
            lane_cache_max_bytes: 1024 * 1024,
            ..CassieRuntimeLimits::default()
        })
        .unwrap(),
    );
    let cache = &runtime.finished_inputs;
    let producer = runtime.query_controls(Instant::now());
    let identity = Identity {
        fact: (1, 2, 3, 4),
        dimension: (1, 3, 1, 2),
        probe: 0,
        build: 0,
        attribute: 1,
        key: 1,
        measure: 2,
    };
    let rows = [Group {
        count: 1,
        ..Group::default()
    }; MAX_GROUPS];
    let capture = cache.capture_groups(identity, &rows, &producer).unwrap();
    let charge = capture.physical.bytes();
    cache.partials.publish(capture, &runtime, &producer);
    let consumer = runtime.query_controls(Instant::now());
    let memory = consumer.request_memory();
    let held = consumer
        .reserve_query_memory(memory.budget() - charge - 256 * 1024)
        .unwrap();
    let one = consumer.reserve_query_memory(1).unwrap();
    let before = memory.budget_refusal_revision();

    // Act
    let short = cache.partials.lookup(identity, &consumer);
    drop(one);
    let exact = cache.partials.lookup(identity, &consumer);

    // Assert
    assert!(short.is_none());
    assert!(exact.is_some());
    assert_eq!(before, memory.budget_refusal_revision());
    drop(exact);
    drop(held);
    assert_eq!(memory.current_bytes(), 0);
}
