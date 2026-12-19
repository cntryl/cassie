//! Weak observations of the active query memory tracker.
use cassie_core::request::{RequestMemory, RequestMemoryTracker};
use std::sync::Weak;

/// Observes the current and peak query memory without retaining the request.
#[derive(Debug, Default)]
pub struct QueryMemoryObservation(Weak<RequestMemoryTracker>);

impl QueryMemoryObservation {
    /// Starts observing a query's memory tracker without extending its lifetime.
    #[must_use]
    pub fn new(memory: &RequestMemory) -> Self {
        Self(memory.downgrade())
    }

    /// Returns current and peak bytes, or zero after the tracker is retired.
    #[must_use]
    pub fn current_and_peak_bytes(&self) -> (usize, usize) {
        self.0.upgrade().map_or((0, 0), |tracker| {
            let current = tracker.current_bytes();
            let peak = tracker.peak_bytes().max(current);
            (current, peak)
        })
    }
}
