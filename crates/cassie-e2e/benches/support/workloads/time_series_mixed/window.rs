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
