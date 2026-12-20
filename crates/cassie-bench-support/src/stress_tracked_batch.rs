use super::{repeat_counted_batch, CassieStressRunner, CountedObservation, StressCase};

impl CassieStressRunner {
    /// Measures a Tier 2 batch with an independent memory tracker. The runner
    /// reads the tracker's high-water mark after the timed interval.
    ///
    /// # Panics
    ///
    /// Panics if the case violates the Tier 2 contract, the batch is empty
    /// or its operation count overflows.
    pub fn measure_counted_batch_with_peak(
        &mut self,
        case: StressCase,
        fixture_invocations: usize,
        mut work: impl FnMut() -> u64,
        peak: impl Fn() -> usize,
    ) {
        let case = case.parameter(
            "fixture_invocations_per_sample",
            fixture_invocations.to_string(),
        );
        self.measure_counted(case, || {
            TrackedBatch::run(fixture_invocations, &mut work, &peak)
        });
    }
}

struct TrackedBatch<'a> {
    completed: u64,
    peak: &'a dyn Fn() -> usize,
}

impl<'a> TrackedBatch<'a> {
    fn run(invocations: usize, work: impl FnMut() -> u64, peak: &'a dyn Fn() -> usize) -> Self {
        Self {
            completed: repeat_counted_batch(invocations, work),
            peak,
        }
    }
}

impl CountedObservation for TrackedBatch<'_> {
    fn completed_operations(&self) -> u64 {
        self.completed
    }

    fn result_cardinality(&self) -> u64 {
        self.completed
    }

    fn candidate_count(&self) -> Option<u64> {
        None
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        Some(u64::try_from((self.peak)()).expect("memory peak fits u64"))
    }

    fn finish_sample(self) {}
}

#[cfg(test)]
mod tests {
    use super::{CountedObservation, TrackedBatch};
    use std::cell::Cell;

    #[test]
    fn should_observe_one_peak_after_all_counted_work() {
        // Arrange
        let reads = Cell::new(0);
        let peak = || {
            reads.set(reads.get() + 1);
            512
        };
        let mut counts = [3, 7].into_iter();

        // Act
        let batch = TrackedBatch::run(2, || counts.next().expect("two invocations"), &peak);

        // Assert
        assert_eq!(batch.completed_operations(), 10);
        assert_eq!(batch.result_cardinality(), 10);
        assert_eq!(reads.get(), 0);
        assert_eq!(batch.peak_query_memory_bytes(), Some(512));
        assert_eq!(reads.get(), 1);
    }
}
