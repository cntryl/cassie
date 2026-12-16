//! Interruption checks inside operator loops.
//!
//! The performance contract (`docs/performance-contracts.md`, "Cancellation
//! and Parallel Work") checks cancellation and the deadline at batch boundaries and inside
//! long-running operators. An operator loop checks cancellation (an atomic
//! load) on every lane and reads the clock for the deadline only on its first
//! lane and then every [`DEADLINE_CHECK_LANES`] lanes, well within one batch.
//!
//! A wait is never amortized: while a test pause can block this query, every
//! lane reads the deadline, so a deadline that passed during the pause is
//! reported at the next check. Waits in production code (`pg_sleep`, lock and
//! storage waits) end with their own exact check.

use super::QueryExecutionControls;
use crate::app::CassieError;

/// Lanes between deadline reads in one operator loop; at most one batch.
pub(crate) const DEADLINE_CHECK_LANES: usize = 256;

const _: () = assert!(DEADLINE_CHECK_LANES <= crate::executor::batch::DEFAULT_BATCH_SIZE);

#[cfg(test)]
thread_local! {
    /// Clock reads for the deadline on this thread, for loop-bound tests.
    static DEADLINE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl QueryExecutionControls {
    /// Whether an operator loop at `lane` reads the deadline: on its first
    /// lane, every [`DEADLINE_CHECK_LANES`] lanes, and on every lane while a
    /// test pause can block this query.
    #[inline]
    pub(crate) fn deadline_due(&self, lane: usize) -> bool {
        lane.is_multiple_of(DEADLINE_CHECK_LANES) || self.test_pause_configured()
    }

    /// [`Self::check_interruption`] for lane `lane` of an operator loop:
    /// cancellation on every lane, the deadline when [`Self::deadline_due`].
    /// Errors map exactly as [`Self::check_interruption`] maps them.
    ///
    /// # Errors
    /// Returns the cancellation or deadline error of this query.
    pub(crate) fn check_interruption_at(&self, lane: usize) -> Result<(), CassieError> {
        if self.deadline_due(lane) || self.is_canceled() {
            self.check_interruption()
        } else {
            Ok(())
        }
    }

    /// Cancellation only, for per-row work inside an operator loop that checks
    /// the deadline with [`Self::check_interruption_at`]. Errors map exactly as
    /// [`Self::check_interruption`] maps them.
    ///
    /// # Errors
    /// Returns the cancellation error of this query.
    pub(crate) fn check_canceled(&self) -> Result<(), CassieError> {
        if self.is_canceled() {
            self.check_interruption()
        } else {
            Ok(())
        }
    }

    /// Whether anything has canceled this request in any phase. Every phase's
    /// [`Self::is_canceled`] implies it, so a lane loop skips the phase check
    /// while it is false.
    #[inline]
    pub(crate) fn cancellation_signaled(&self) -> bool {
        self.cancellation.0.is_canceled()
    }

    /// Whether [`Self::aggregate_input_retained`] can pause this query: a
    /// test boundary after which its caller checks the deadline exactly.
    pub(crate) fn aggregate_pause_configured(&self) -> bool {
        self.cancellation.3.is_some()
    }

    #[inline]
    fn test_pause_configured(&self) -> bool {
        self.cancellation.2.is_some() || self.cancellation.3.is_some()
    }

    #[cfg(test)]
    pub(crate) fn record_deadline_read() {
        DEADLINE_READS.set(DEADLINE_READS.get() + 1);
    }

    /// Deadline clock reads on this thread so far.
    #[cfg(test)]
    pub(crate) fn deadline_reads() -> usize {
        DEADLINE_READS.get()
    }
}

#[cfg(test)]
#[path = "lane_checks_tests.rs"]
mod tests;
