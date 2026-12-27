//! One-shot request pressure for real-wire ordered scratch tests.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use cassie_core::request::{RequestMemory, RequestMemoryReservation};

use crate::app::Cassie;
use crate::runtime::RuntimeState;
use cassie_runtime::controls::QueryExecutionControls;

mod join_retry;
pub use join_retry::{at_next_join_retry, JoinRetryArm, JoinRetryEvent};
pub(crate) use join_retry::{take_join_retry_probe, JoinRetryProbe};
mod page_pause;
pub use page_pause::at_next_cursor_page;
pub(crate) use page_pause::before_cursor_page;
mod retry_pause;
pub(crate) use retry_pause::after_fitting_refusal;
pub use retry_pause::{pause_before_sort_retry, SortRetryPause};

#[derive(Clone, Copy)]
enum Budget {
    Local,
    Shared,
}

enum Pressure {
    Local,
    Shared(RequestMemory),
}

fn armed() -> &'static Mutex<HashMap<usize, Budget>> {
    static ARMED: OnceLock<Mutex<HashMap<usize, Budget>>> = OnceLock::new();
    ARMED.get_or_init(Mutex::default)
}

thread_local! {
    static PRESSURE: RefCell<Option<Pressure>> = const { RefCell::new(None) };
}

struct Restore(Option<Pressure>);

impl Drop for Restore {
    fn drop(&mut self) {
        PRESSURE.replace(self.0.take());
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
    arm(cassie, Budget::Local)
}

/// Arms one real shared-pool refusal at the fitting sort reservation.
///
/// # Panics
/// Panics if this instance already has an armed hook.
#[must_use]
pub fn refuse_next_shared_sort_workspace(cassie: &Cassie) -> SortWorkspacePressure {
    arm(cassie, Budget::Shared)
}

fn arm(cassie: &Cassie, budget: Budget) -> SortWorkspacePressure {
    let runtime = Arc::downgrade(cassie.runtime());
    assert!(armed()
        .lock()
        .expect("workspace pressure registry")
        .insert(runtime.as_ptr() as usize, budget)
        .is_none());
    SortWorkspacePressure(runtime)
}

pub(crate) fn with_pressure<T>(cassie: &Cassie, execute: impl FnOnce() -> T) -> T {
    let hook = armed()
        .lock()
        .expect("workspace pressure registry")
        .remove(&(Arc::as_ptr(cassie.runtime()) as usize));
    let pressure = hook.map(|budget| match budget {
        Budget::Local => Pressure::Local,
        Budget::Shared => Pressure::Shared(cassie.runtime().shared_query_memory_for_sort_test()),
    });
    let _restore = Restore(PRESSURE.replace(pressure));
    execute()
}

pub(crate) fn workspace_pressure(
    controls: &QueryExecutionControls,
    bytes: usize,
) -> Option<RequestMemoryReservation> {
    let pressure = PRESSURE.take()?;
    let memory = match &pressure {
        Pressure::Local => controls.request_memory(),
        Pressure::Shared(memory) => memory,
    };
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
