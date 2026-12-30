use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PacedWindowStep {
    Offer,
    Wait(Duration),
    Complete,
}

impl PacedWindowStep {
    pub(super) fn at(now: Instant, next_batch: Instant, end: Instant) -> Self {
        if now >= end {
            Self::Complete
        } else if now >= next_batch {
            Self::Offer
        } else {
            // Exhausting scheduled offers does not close the measurement window.
            Self::Wait(next_batch.min(end).duration_since(now))
        }
    }
}

/// A sampler can run between the total and correction updates. Publish the
/// steady delta once so a partially observed correction cannot create backlog.
#[derive(Default)]
pub(super) struct SteadyAcknowledgements(AtomicU64);

impl SteadyAcknowledgements {
    pub(super) fn record(&self, total: u64, corrections: u64) {
        self.0.fetch_add(total - corrections, Ordering::Release);
    }

    pub(super) fn count(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

pub(super) struct WindowBacklog {
    pub(super) growth: i64,
    pub(super) stable: bool,
}

impl WindowBacklog {
    pub(super) fn measure(
        start: u64,
        end: u64,
        samples: &[u64],
        tail_seconds: usize,
        batch_size: u64,
    ) -> Self {
        let growth =
            i64::try_from(end).unwrap_or(i64::MAX) - i64::try_from(start).unwrap_or(i64::MAX);
        let tail = &samples[samples.len().saturating_sub(tail_seconds)..];
        let stable = tail
            .iter()
            .min()
            .zip(tail.iter().max())
            .is_some_and(|(min, max)| {
                growth <= 0 && end <= batch_size * 2 && max - min <= batch_size * 4
            });
        Self { growth, stable }
    }
}
