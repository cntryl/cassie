//! Request-owned directories and cancellable RR commit write gates.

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

/// Takes every gate in the given order, as long as that takes.
pub(super) fn lock_all(gates: &[Arc<ReentrantMutex<()>>]) -> Vec<ReentrantMutexGuard<'_, ()>> {
    let _wait = wait(WaitKind::TableGate);
    gates.iter().map(|gate| gate.lock()).collect()
}

fn lock<'a>(
    gate: &'a ReentrantMutex<()>,
    controls: &StorageRequestContext<'_>,
    boundary: WaitBoundary,
) -> Result<ReentrantMutexGuard<'a, ()>, CassieError> {
    let mut shown = None;
    loop {
        NativePublicationControlScope::check_interruption(controls)?;
        if let Some(guard) = gate.try_lock_for(Duration::from_millis(2)) {
            NativePublicationControlScope::check_interruption(controls)?;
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
