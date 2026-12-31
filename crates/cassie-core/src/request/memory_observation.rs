//! Thread-local counts of logical atomics executed by request memory trackers.

use std::cell::RefCell;

use serde::Serialize;

use super::RequestMemoryTracker;

#[cfg(test)]
mod tests;

thread_local! {
    static COUNTS: RefCell<Option<Observation>> = const { RefCell::new(None) };
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct AccountingOperations {
    used_loads: u64,
    cas_successes: u64,
    cas_failures: u64,
    admitted_adds: u64,
    admitted_subtracts: u64,
    used_rollbacks: u64,
    used_releases: u64,
    peak_loads: u64,
    peak_updates: u64,
    refusal_updates: u64,
    status_loads: u64,
}

impl AccountingOperations {
    fn total(&self) -> u64 {
        self.used_loads
            + self.cas_successes
            + self.cas_failures
            + self.admitted_adds
            + self.admitted_subtracts
            + self.used_rollbacks
            + self.used_releases
            + self.peak_loads
            + self.peak_updates
            + self.refusal_updates
            + self.status_loads
    }
}

#[derive(Default, Serialize)]
pub struct Observation {
    // The shared root or a standalone tracker.
    root: AccountingOperations,
    // A request or intermediate tracker with a shared parent.
    linked: AccountingOperations,
}

impl Observation {
    #[must_use]
    pub fn total(&self) -> u64 {
        self.root.total() + self.linked.total()
    }

    /// Returns the totals for root trackers and trackers with a shared parent.
    #[must_use]
    pub fn split_totals(&self) -> (u64, u64) {
        (self.root.total(), self.linked.total())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Operation {
    UsedLoad,
    CasSuccess,
    CasFailure,
    AdmittedAdd,
    AdmittedSubtract,
    UsedRollback,
    UsedRelease,
    PeakLoad,
    PeakUpdate,
    RefusalUpdate,
    StatusLoad,
}

pub(super) fn record(tracker: &RequestMemoryTracker, operation: Operation) {
    let _ = COUNTS.try_with(|slot| {
        if let Some(counts) = slot.borrow_mut().as_mut() {
            let tracker_counts = if tracker.shared.is_some() {
                &mut counts.linked
            } else {
                &mut counts.root
            };
            let count = match operation {
                Operation::UsedLoad => &mut tracker_counts.used_loads,
                Operation::CasSuccess => &mut tracker_counts.cas_successes,
                Operation::CasFailure => &mut tracker_counts.cas_failures,
                Operation::AdmittedAdd => &mut tracker_counts.admitted_adds,
                Operation::AdmittedSubtract => &mut tracker_counts.admitted_subtracts,
                Operation::UsedRollback => &mut tracker_counts.used_rollbacks,
                Operation::UsedRelease => &mut tracker_counts.used_releases,
                Operation::PeakLoad => &mut tracker_counts.peak_loads,
                Operation::PeakUpdate => &mut tracker_counts.peak_updates,
                Operation::RefusalUpdate => &mut tracker_counts.refusal_updates,
                Operation::StatusLoad => &mut tracker_counts.status_loads,
            };
            *count += 1;
        }
    });
}

struct Capture;

impl Drop for Capture {
    fn drop(&mut self) {
        COUNTS.with(|slot| *slot.borrow_mut() = None);
    }
}

/// Measures executed tracker operations on the calling thread during `request`.
/// The closure must include result drop when measuring a complete lease lifecycle.
///
/// # Panics
/// Panics if a measurement is already active on this thread.
pub fn measure<T>(request: impl FnOnce() -> T) -> (T, Observation) {
    COUNTS.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(slot.is_none(), "nested request memory observation");
        *slot = Some(Observation::default());
    });
    let capture = Capture;
    let result = request();
    let counts = COUNTS.with(|slot| slot.borrow_mut().take().expect("active observation"));
    drop(capture);
    (result, counts)
}
