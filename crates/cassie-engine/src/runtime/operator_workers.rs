use super::{Arc, RuntimeState};
use cassie_runtime::engine_support::WorkerLease;

/// Operator-worker capacity held by one parallel operator. The lease policy
/// (limit and minimum grant) lives in the engine; the accounting is shared.
pub(crate) struct OperatorWorkerGuard(WorkerLease);

impl OperatorWorkerGuard {
    #[must_use]
    pub(crate) fn workers(&self) -> usize {
        self.0.workers()
    }
}

impl RuntimeState {
    pub(crate) fn try_acquire_operator_workers(
        self: &Arc<Self>,
        requested: usize,
    ) -> Option<OperatorWorkerGuard> {
        let limit = self
            .limits
            .parallel_scan_workers
            .max(self.limits.parallel_scoring_workers)
            .max(self.limits.parallel_aggregation_workers)
            .max(1) as u64;
        WorkerLease::try_acquire(&self.active_operator_workers, limit, requested, 2)
            .map(OperatorWorkerGuard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;

    #[test]
    fn should_prevent_operator_worker_permit_oversubscription() {
        // Arrange
        let limits = CassieRuntimeLimits {
            parallel_scan_workers: 2,
            ..CassieRuntimeLimits::default()
        };
        let runtime = Arc::new(RuntimeState::new(limits).unwrap());
        let first = runtime
            .try_acquire_operator_workers(2)
            .expect("first operator permits");

        // Act
        let rejected = runtime.try_acquire_operator_workers(2);
        let active = runtime.snapshot().runtime.active_operator_workers;
        drop(first);
        let after_release = runtime
            .try_acquire_operator_workers(2)
            .expect("released permits");

        // Assert
        assert!(rejected.is_none());
        assert_eq!(active, 2);
        assert_eq!(after_release.workers(), 2);
        drop(after_release);
        assert_eq!(runtime.snapshot().runtime.active_operator_workers, 0);
    }
}
