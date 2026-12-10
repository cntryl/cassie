//! One-shot request pressure for real-wire ordered scratch tests.

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use cassie_core::request::RequestMemoryReservation;

use crate::app::Cassie;
use crate::runtime::{QueryExecutionControls, RuntimeState};

fn armed() -> &'static Mutex<HashSet<usize>> {
    static ARMED: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();
    ARMED.get_or_init(Mutex::default)
}

thread_local! {
    static PRESSURE: Cell<bool> = const { Cell::new(false) };
}

struct Restore(bool);

impl Drop for Restore {
    fn drop(&mut self) {
        PRESSURE.set(self.0);
    }
}

/// A fixture-local injection. The select still has to reach a real reservation.
#[doc(hidden)]
pub struct SortWorkspacePressure(Weak<RuntimeState>);

impl Drop for SortWorkspacePressure {
    fn drop(&mut self) {
        armed()
            .lock()
            .expect("workspace pressure registry")
            .remove(&(self.0.as_ptr() as usize));
    }
}

/// Arms the next root fitting attempt for one test instance.
///
/// # Panics
/// Panics if that instance already has an armed hook.
#[must_use]
pub fn refuse_next_local_sort_workspace(cassie: &Cassie) -> SortWorkspacePressure {
    let runtime = Arc::downgrade(cassie.runtime());
    assert!(armed()
        .lock()
        .expect("workspace pressure registry")
        .insert(runtime.as_ptr() as usize));
    SortWorkspacePressure(runtime)
}

pub(crate) fn with_pressure<T>(cassie: &Cassie, execute: impl FnOnce() -> T) -> T {
    let enabled = armed()
        .lock()
        .expect("workspace pressure registry")
        .remove(&(Arc::as_ptr(cassie.runtime()) as usize));
    let _restore = Restore(PRESSURE.replace(enabled));
    execute()
}

pub(crate) fn workspace_pressure(
    controls: &QueryExecutionControls,
    bytes: usize,
) -> Option<RequestMemoryReservation> {
    if !PRESSURE.replace(false) {
        return None;
    }
    let memory = controls.request_memory();
    let pressure = memory
        .budget()
        .checked_add(1)
        .and_then(|limit| limit.checked_sub(memory.current_bytes()))
        .and_then(|free| free.checked_sub(bytes))
        .filter(|pressure| *pressure > 0)
        .expect("the unpressured fixture fits the run workspace");
    Some(
        memory
            .reserve(pressure)
            .expect("admit test pressure before real sort reservation"),
    )
}
