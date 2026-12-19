//! Shared cadence for interruption checks in operator loops.

/// Lanes between deadline reads in one operator loop.
pub const DEADLINE_CHECK_LANES: usize = 256;

/// Whether an operator loop reads its deadline at the given lane.
#[must_use]
#[inline]
pub fn deadline_due(lane: usize, test_pause_configured: bool) -> bool {
    lane.is_multiple_of(DEADLINE_CHECK_LANES) || test_pause_configured
}
