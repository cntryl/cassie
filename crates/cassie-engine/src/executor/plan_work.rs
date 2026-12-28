//! Trace-only observations of plan preparation and execution.
use std::time::Instant;

pub(crate) struct Work(Option<Instant>);

impl Work {
    #[inline]
    pub(crate) fn start() -> Self {
        Self(
            tracing::enabled!(target: "cassie::typed_profile", tracing::Level::TRACE)
                .then(Instant::now),
        )
    }

    #[inline]
    pub(crate) fn finish(self, phase: &'static str, outcome: &'static str, bytes: usize) {
        if let Some(started) = self.0 {
            tracing::trace!(target: "cassie::typed_profile", event = "typed_plan_work",
                phase, outcome, elapsed_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
                count = 1_u64, retained_bytes = u64::try_from(bytes).unwrap_or(u64::MAX));
        }
    }
}
