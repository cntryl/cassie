//! Runtime-owned creation and observation of request controls.

use std::time::Instant;

use cassie_core::request::RequestMemory;
use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};

use super::RuntimeState;

impl RuntimeState {
    /// Creates an independent request owner of this runtime's shared allowance.
    #[doc(hidden)]
    #[must_use]
    pub fn query_controls_with_cancellation(
        &self,
        started_at: Instant,
        cancellation: QueryCancellationHandle,
    ) -> QueryExecutionControls {
        let budget = self.limits.query_memory_budget_bytes;
        let memory = self.shared_query_memory.as_ref().map_or_else(
            || RequestMemory::new(budget),
            |shared| RequestMemory::with_shared_budget(budget, shared),
        );
        QueryExecutionControls::with_memory(&self.limits, started_at, cancellation, memory)
    }

    #[doc(hidden)]
    pub fn record_query_peak_memory(&self, peak_bytes: usize) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query.peak_accounted_memory_bytes = metrics
            .query
            .peak_accounted_memory_bytes
            .max(peak_bytes as u64);
    }

    #[cfg(any(test, feature = "transport-test-hooks"))]
    pub(crate) fn shared_query_memory_for_sort_test(&self) -> RequestMemory {
        self.shared_query_memory
            .as_ref()
            .expect("configured shared workspace test budget")
            .clone()
    }

    #[cfg(feature = "scratch-held-write-test-hooks")]
    #[doc(hidden)]
    #[must_use]
    pub fn shared_query_memory_bytes_for_sort_test(&self) -> usize {
        self.shared_query_memory
            .as_ref()
            .map_or(0, RequestMemory::current_bytes)
    }

    #[doc(hidden)]
    pub fn record_query_memory(&self, controls: &QueryExecutionControls) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query.current_accounted_memory_bytes = controls.current_query_memory_bytes() as u64;
        *self
            .query_memory_observation
            .lock()
            .expect("query memory observation") =
            cassie_runtime::request::QueryMemoryObservation::new(controls.request_memory());
        metrics.query.peak_accounted_memory_bytes = metrics
            .query
            .peak_accounted_memory_bytes
            .max(controls.peak_query_memory_bytes() as u64);
    }
}

#[cfg(test)]
mod tests {
    use crate::config::CassieRuntimeLimits;
    use cassie_runtime::controls::QueryExecutionControls;
    use std::time::Instant;

    fn controls_with_budget(bytes: usize) -> QueryExecutionControls {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: bytes,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    }

    #[test]
    fn should_observe_query_memory_until_the_last_result_alias_is_dropped() {
        // Arrange
        let runtime = super::RuntimeState::new(CassieRuntimeLimits::default()).unwrap();
        let controls = controls_with_budget(1_048_576);
        let tracker = controls.request_memory().downgrade();
        let mut builder = cassie_runtime::QueryResult::try_builder(&controls).expect("builder");
        builder
            .try_push_row(&[cassie_core::types::Value::String(
                "retained output".repeat(32),
            )])
            .expect("row");
        let result = builder.finish().expect("result");
        let alias = result.clone();
        runtime.record_query_memory(&controls);

        // Act
        let retained = runtime.snapshot().query.current_accounted_memory_bytes;
        drop(controls);
        drop(result);
        let aliased = runtime.snapshot().query.current_accounted_memory_bytes;
        drop(alias);
        let retired = runtime.snapshot().query.current_accounted_memory_bytes;
        let tracker_retired = tracker.upgrade().is_none();

        // Assert
        assert!(retained > 0);
        assert_eq!(aliased, retained);
        assert_eq!(retired, 0);
        assert!(tracker_retired);
    }

    #[test]
    fn should_observe_memory_peak_when_a_retained_output_lease_grows() {
        // Arrange
        let runtime = super::RuntimeState::new(CassieRuntimeLimits::default()).unwrap();
        let controls = controls_with_budget(1_048_576);
        let mut builder = cassie_runtime::QueryResult::try_builder(&controls).expect("builder");
        builder
            .try_push_row(&[cassie_core::types::Value::String("output".to_owned())])
            .expect("row");
        let result = builder.finish().expect("result");
        runtime.record_query_memory(&controls);
        let recorded_peak = runtime.snapshot().query.peak_accounted_memory_bytes;

        // Act
        // Frontend frame copies reserve sibling leases after query execution is recorded.
        let scratch = result
            .admission()
            .try_sibling(8192)
            .expect("frontend scratch");
        let live = runtime.snapshot().query;
        let tracker_peak = controls.peak_query_memory_bytes() as u64;
        drop(scratch);
        drop(result);
        drop(controls);
        let retired = runtime.snapshot().query;

        // Assert
        assert!(live.current_accounted_memory_bytes > recorded_peak);
        assert!(live.peak_accounted_memory_bytes >= live.current_accounted_memory_bytes);
        assert_eq!(live.peak_accounted_memory_bytes, tracker_peak);
        assert_eq!(retired.current_accounted_memory_bytes, 0);
        assert_eq!(retired.peak_accounted_memory_bytes, tracker_peak);
    }
}
