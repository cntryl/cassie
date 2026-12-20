//! Interruption checks inside operator loops.
//!
//! Cancellation is an atomic load on each lane. The deadline cadence is owned
//! by cassie-runtime and stays within one default operator batch. Test pauses
//! force a deadline check on every lane so elapsed time is observed immediately
//! after a pause. Production waits retain their exact checks at their boundaries.

use super::QueryExecutionControls;
use crate::CassieError;

use crate::request::DEADLINE_CHECK_LANES;

const _: () = assert!(DEADLINE_CHECK_LANES <= super::DEFAULT_BATCH_SIZE);

#[cfg(test)]
thread_local! {
    /// Clock reads for the deadline on this thread, for loop-bound tests.
    static DEADLINE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl QueryExecutionControls {
    /// Whether an operator loop at lane reads the deadline.
    #[inline]
    #[must_use]
    pub fn deadline_due(&self, lane: usize) -> bool {
        crate::request::deadline_due(lane, self.test_pause_configured())
    }

    /// Checks cancellation every lane and the deadline at the runtime cadence.
    ///
    /// # Errors
    /// Returns the cancellation or deadline error of this query.
    pub fn check_interruption_at(&self, lane: usize) -> Result<(), CassieError> {
        if self.deadline_due(lane) || self.is_canceled() {
            self.check_interruption()
        } else {
            Ok(())
        }
    }

    /// Cancellation only, for work that checks the deadline at its loop boundary.
    ///
    /// # Errors
    /// Returns the cancellation error of this query.
    pub fn check_canceled(&self) -> Result<(), CassieError> {
        if self.is_canceled() {
            self.check_interruption()
        } else {
            Ok(())
        }
    }

    /// Whether any phase has canceled this request. This avoids a phase check
    /// while the shared cancellation signal remains false.
    #[inline]
    #[must_use]
    pub fn cancellation_signaled(&self) -> bool {
        self.cancellation.0.is_canceled()
    }

    /// Whether aggregate input retention has an active test pause.
    #[must_use]
    pub fn aggregate_pause_configured(&self) -> bool {
        self.cancellation.3.is_some()
    }

    #[inline]
    fn test_pause_configured(&self) -> bool {
        self.cancellation.2.is_some() || self.cancellation.3.is_some()
    }

    #[cfg(test)]
    pub fn record_deadline_read() {
        DEADLINE_READS.set(DEADLINE_READS.get() + 1);
    }

    /// Deadline clock reads on this thread so far.
    #[cfg(test)]
    #[must_use]
    pub fn deadline_reads() -> usize {
        DEADLINE_READS.get()
    }
}

#[cfg(test)]
#[path = "lane_checks_tests.rs"]
mod tests;
