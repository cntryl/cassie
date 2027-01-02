//! Request-owned directories and cancellable write gates.

use cassie_runtime::backend_wait::{wait, WaitKind};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{ReentrantMutex, ReentrantMutexGuard};

use super::{CassieError, Midge, NativePublicationControlScope};
use crate::adapter::{QueryMemoryReservation, StorageRequestContext};
use cassie_core::request::accounted::allocation::try_reserve_vec;

struct Directory<T> {
    values: Vec<T>,
    memory: QueryMemoryReservation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitBoundary {
    Referential,
    Collection,
}

pub(super) fn with_controls<T, E>(
    midge: &Midge,
    collections: &[String],
    referential: Option<&ReentrantMutex<()>>,
    controls: &StorageRequestContext<'_>,
    operation: impl FnOnce() -> Result<T, E>,
) -> Result<T, E>
where
    E: From<CassieError>,
{
    NativePublicationControlScope::check_interruption(controls)?;
    let names = admitted_names(collections, controls)?;
    let (values, memory) =
        try_reserve_vec(names.values.len(), &names.memory).map_err(CassieError::from)?;
    let mut gates = Directory { values, memory };
    for name in &names.values {
        NativePublicationControlScope::check_interruption(controls)?;
        gates.values.push(midge.collection_write_gate(name));
    }
    drop(names);
    if holds_all(&gates.values) {
        return operation();
    }
    let (values, memory) =
        try_reserve_vec(gates.values.len(), &gates.memory).map_err(CassieError::from)?;
    let mut guards = Directory { values, memory };
    let _referential = referential
        .map(|gate| lock(gate, controls, WaitBoundary::Referential))
        .transpose()?;
    for gate in &gates.values {
        guards
            .values
            .push(lock(gate, controls, WaitBoundary::Collection)?);
    }
    NativePublicationControlScope::check_interruption(controls)?;
    operation()
}

fn admitted_names(
    collections: &[String],
    controls: &StorageRequestContext<'_>,
) -> Result<Directory<String>, CassieError> {
    let bytes = collections.iter().try_fold(0_usize, |bytes, name| {
        bytes
            .checked_add(name.len())
            .ok_or_else(|| CassieError::ResourceLimit("commit gate name size overflow".to_owned()))
    })?;
    let strings = controls.reserve_query_memory(bytes)?;
    let (values, mut memory) = try_reserve_vec(collections.len(), &strings)?;
    memory.absorb(strings);
    let mut names = Directory { values, memory };
    for name in collections {
        NativePublicationControlScope::check_interruption(controls)?;
        names.values.push(name.to_ascii_lowercase());
    }
    names.values.sort_unstable();
    names.values.dedup();
    Ok(names)
}

/// Whether this thread holds every gate already. The referential gate comes
/// before all others, so a thread that holds one of them must not wait for it.
fn holds_all(gates: &[Arc<ReentrantMutex<()>>]) -> bool {
    !gates.is_empty() && gates.iter().all(|gate| gate.is_owned_by_current_thread())
}

impl Midge {
    /// Holds the referential gate and the write gates of `collections`.
    pub fn with_collection_write_gates<T>(
        &self,
        collections: &[String],
        operation: impl FnOnce() -> T,
    ) -> T {
        let gates = self.sorted_gates(collections);
        if holds_all(&gates) {
            return operation();
        }
        let _referential_guard =
            lock_direct(&self.referential_write_gate, WaitBoundary::Referential);
        let _guards = lock_all(&gates);
        operation()
    }

    /// Like [`Self::with_collection_write_gates`], but waits for each gate in
    /// bounded steps and returns the first interruption `check` reports. No gate
    /// is retained when the wait is interrupted.
    ///
    /// # Errors
    /// Returns the interruption error or the operation's error.
    pub fn with_collection_write_gates_interruptible<T, E>(
        &self,
        collections: &[String],
        check: impl Fn() -> Result<(), E>,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let gates = self.sorted_gates(collections);
        if holds_all(&gates) {
            check()?;
            return operation();
        }
        let _referential_guard = lock_checked(
            &self.referential_write_gate,
            WaitBoundary::Referential,
            &check,
        )?;
        let _guards = lock_all_checked(&gates, &check)?;
        operation()
    }

    /// Like [`Self::with_collection_gates`], but waits for each gate in bounded
    /// steps and returns the first interruption `check` reports. No gate is
    /// retained when the wait is interrupted.
    ///
    /// # Errors
    /// Returns the interruption error or the operation's error.
    pub fn with_collection_gates_interruptible<T, E>(
        &self,
        collections: &[String],
        check: impl Fn() -> Result<(), E>,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let gates = self.sorted_gates(collections);
        let _guards = lock_all_checked(&gates, &check)?;
        operation()
    }

    /// Holds only the per-collection write gates, without the global referential
    /// gate. Use it only for writes to collections outside any FOREIGN KEY.
    #[doc(hidden)]
    pub fn with_collection_gates<T>(
        &self,
        collections: &[String],
        operation: impl FnOnce() -> T,
    ) -> T {
        let gates = self.sorted_gates(collections);
        let _guards = lock_all(&gates);
        operation()
    }

    fn sorted_gates(&self, collections: &[String]) -> Vec<Arc<ReentrantMutex<()>>> {
        let mut names = collections
            .iter()
            .map(|collection| collection.to_ascii_lowercase())
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        names
            .iter()
            .map(|collection| self.collection_write_gate(collection))
            .collect()
    }
}

/// Takes every gate in the given order, as long as that takes.
fn lock_all(gates: &[Arc<ReentrantMutex<()>>]) -> Vec<ReentrantMutexGuard<'_, ()>> {
    let _wait = wait(WaitKind::TableGate);
    gates
        .iter()
        .map(|gate| lock_direct(gate, WaitBoundary::Collection))
        .collect()
}

/// Takes every gate in the given order, or none when `check` interrupts.
fn lock_all_checked<'a, E>(
    gates: &'a [Arc<ReentrantMutex<()>>],
    check: &impl Fn() -> Result<(), E>,
) -> Result<Vec<ReentrantMutexGuard<'a, ()>>, E> {
    gates
        .iter()
        .map(|gate| lock_checked(gate, WaitBoundary::Collection, check))
        .collect()
}

fn lock_direct(gate: &ReentrantMutex<()>, boundary: WaitBoundary) -> ReentrantMutexGuard<'_, ()> {
    #[cfg(feature = "replay-benchmark-observation")]
    let start = super::native_metrics::gate_start();
    let guard = gate.lock();
    #[cfg(feature = "replay-benchmark-observation")]
    record_acquisition(start, boundary);
    #[cfg(not(feature = "replay-benchmark-observation"))]
    let _ = boundary;
    guard
}

#[cfg(feature = "replay-benchmark-observation")]
fn record_acquisition(start: Option<std::time::Instant>, boundary: WaitBoundary) {
    super::native_metrics::record_gate(start, |gates| match boundary {
        WaitBoundary::Collection => &mut gates.collection,
        WaitBoundary::Referential => &mut gates.referential,
    });
}

fn lock<'a>(
    gate: &'a ReentrantMutex<()>,
    controls: &StorageRequestContext<'_>,
    boundary: WaitBoundary,
) -> Result<ReentrantMutexGuard<'a, ()>, CassieError> {
    lock_checked(gate, boundary, &|| {
        NativePublicationControlScope::check_interruption(controls)
    })
}

/// Takes `gate` unless `check` reports an interruption before or after it does.
fn lock_checked<'a, E>(
    gate: &'a ReentrantMutex<()>,
    boundary: WaitBoundary,
    check: &impl Fn() -> Result<(), E>,
) -> Result<ReentrantMutexGuard<'a, ()>, E> {
    let mut shown = None;
    #[cfg(feature = "replay-benchmark-observation")]
    let start = super::native_metrics::gate_start();
    loop {
        check()?;
        if let Some(guard) = gate.try_lock_for(Duration::from_millis(2)) {
            #[cfg(feature = "replay-benchmark-observation")]
            record_acquisition(start, boundary);
            check()?;
            return Ok(guard);
        }
        observe_wait_boundary(boundary);
        shown.get_or_insert_with(|| wait(WaitKind::TableGate));
    }
}

#[cfg(test)]
fn observe_wait_boundary(boundary: WaitBoundary) {
    tests::observe_wait(boundary);
}
#[cfg(not(test))]
fn observe_wait_boundary(_: WaitBoundary) {}

#[cfg(test)]
mod tests;
