//! Instance-scoped controls for wire ownership tests.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::app::Cassie;
use crate::runtime::RuntimeState;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
enum Kind {
    #[cfg(feature = "scratch-held-write-test-hooks")]
    Handoff,
    Resume,
    Output,
}

fn hooks() -> &'static Mutex<HashSet<(usize, Kind)>> {
    static HOOKS: OnceLock<Mutex<HashSet<(usize, Kind)>>> = OnceLock::new();
    HOOKS.get_or_init(Mutex::default)
}

pub(in crate::pgwire::connection) struct Guard(Weak<RuntimeState>, Kind);

impl Drop for Guard {
    fn drop(&mut self) {
        hooks()
            .lock()
            .unwrap()
            .remove(&(self.0.as_ptr() as usize, self.1));
    }
}

fn install(cassie: &Cassie, kind: Kind) -> Guard {
    assert!(hooks().lock().unwrap().insert((key(cassie), kind)));
    Guard(Arc::downgrade(cassie.runtime()), kind)
}

pub(super) fn key(cassie: &Cassie) -> usize {
    Arc::as_ptr(cassie.runtime()) as usize
}

#[cfg(feature = "scratch-held-write-test-hooks")]
pub(in crate::pgwire::connection) fn hold_sort_spill_handoff_for_test(cassie: &Cassie) -> Guard {
    install(cassie, Kind::Handoff)
}

#[cfg(feature = "scratch-held-write-test-hooks")]
pub(super) fn take_handoff(key: usize) -> bool {
    hooks().lock().unwrap().remove(&(key, Kind::Handoff))
}

pub(in crate::pgwire::connection) fn refuse_sort_spill_resume_exposure_for_test(
    cassie: &Cassie,
) -> Guard {
    install(cassie, Kind::Resume)
}

pub(super) fn resume_pressure(
    cassie: &Cassie,
    controls: &QueryExecutionControls,
) -> Option<QueryMemoryReservation> {
    if !hooks().lock().unwrap().remove(&(key(cassie), Kind::Resume)) {
        return None;
    }
    let memory = controls.request_memory();
    let leave = 14 * 1024 - 1;
    let pressure = memory.budget() - memory.current_bytes() - leave;
    Some(
        controls
            .reserve_query_memory(pressure)
            .expect("near-limit resume request"),
    )
}

pub(in crate::pgwire::connection) fn fail_sort_spill_row_write_for_test(cassie: &Cassie) -> Guard {
    install(cassie, Kind::Output)
}

pub(super) fn fail_row_write(cassie: &Cassie) -> bool {
    hooks().lock().unwrap().remove(&(key(cassie), Kind::Output))
}
