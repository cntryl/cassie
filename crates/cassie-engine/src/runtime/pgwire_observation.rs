//! Feature-gated, process-wide pgwire worker attribution for benchmark runs.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Serialize;

use super::{QueryWorkerPermit, RuntimeState};
use cassie_runtime::CassieError;
use cassie_storage::adapter::{HashCommitStages, PgwireWorkerObservation, WorkerGates};

/// Completed pgwire SQL worker reservations. Queued time starts at the first
/// failed acquisition and ends at the final interruption check, before dispatch.
/// Transactions bypassing this cap and requests dropped before completion are
/// outside these totals.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PgwireQueryAdmissionTotals {
    pub immediate_grants: u64,
    pub queued_grants: u64,
    /// Notifications followed by another failed acquisition, summed over completed waits.
    pub queued_rewaits: u64,
    pub queued_grant_elapsed_ns: u64,
    pub queued_cancellations: u64,
    pub queued_cancellation_elapsed_ns: u64,
    pub queued_deadlines: u64,
    pub queued_deadline_elapsed_ns: u64,
}

/// Totals for completed blocking workers of one operation label. Operation
/// time includes native commit and post-commit time; those fields overlap and
/// must not be added to it. Cleanup runs after the operation. Native counts
/// cover the worker thread only, not other workers or the Midge engine. They
/// report the direct native commit result before later adapter or publication
/// handling, so they are not worker or client acknowledgement outcomes. An
/// injected pre-commit unknown bypasses this native observer entirely.
/// Workers that panic retain no native details and increment
/// `workers_without_observation`. Primary means every commit outside a named
/// maintenance scope; it is not limited to the row and checkpoint transaction.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PgwireWorkerTotals {
    pub gates: WorkerGates,
    pub workers: u64,
    pub workers_without_observation: u64,
    pub dispatch_to_start_elapsed_ns: u64,
    pub operation_elapsed_ns: u64,
    pub cleanup_elapsed_ns: u64,
    pub post_commit_calls: u64,
    pub post_commit_elapsed_ns: u64,
    pub native_attempts: u64,
    pub native_successes: u64,
    pub native_failures: u64,
    pub native_unknown_outcomes: u64,
    pub native_primary_attempts: u64,
    pub native_column_attempts: u64,
    pub native_hash_attempts: u64,
    pub native_time_series_attempts: u64,
    pub native_buffered_attempts: u64,
    pub native_sync_attempts: u64,
    pub native_cloud_async_attempts: u64,
    pub native_cloud_strict_attempts: u64,
    pub native_best_effort_attempts: u64,
    pub native_primary_buffered_attempts: u64,
    pub native_maintenance_barrier_attempts: u64,
    pub native_elapsed_ns: u64,
    pub native_primary_elapsed_ns: u64,
    pub native_column_elapsed_ns: u64,
    pub native_hash_elapsed_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_hash_stages: Option<Box<HashCommitStages>>,
    pub native_time_series_elapsed_ns: u64,
}

impl RuntimeState {
    pub(super) fn record_pgwire_query_admission(
        &self,
        waited: Option<Duration>,
        rewaits: u64,
        outcome: &Result<Option<QueryWorkerPermit>, CassieError>,
    ) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        let totals = &mut metrics.pgwire.query_worker_admission;
        totals.queued_rewaits = totals.queued_rewaits.saturating_add(rewaits);
        match (waited, outcome) {
            (None, Ok(Some(_))) => totals.immediate_grants += 1,
            (Some(wait), Ok(Some(_))) => {
                totals.queued_grants += 1;
                totals.queued_grant_elapsed_ns =
                    totals.queued_grant_elapsed_ns.saturating_add(ns(wait));
            }
            (Some(wait), Err(CassieError::QueryCanceled)) => {
                totals.queued_cancellations += 1;
                totals.queued_cancellation_elapsed_ns = totals
                    .queued_cancellation_elapsed_ns
                    .saturating_add(ns(wait));
            }
            (Some(wait), Err(CassieError::DeadlineExceeded)) => {
                totals.queued_deadlines += 1;
                totals.queued_deadline_elapsed_ns =
                    totals.queued_deadline_elapsed_ns.saturating_add(ns(wait));
            }
            _ => {}
        }
    }

    /// Copy the cumulative worker totals for exchange attribution.
    ///
    /// # Panics
    /// Panics if the runtime metrics lock is poisoned.
    #[doc(hidden)]
    #[must_use]
    pub fn pgwire_worker_observations(&self) -> BTreeMap<String, PgwireWorkerTotals> {
        self.metrics
            .lock()
            .expect("runtime metrics")
            .pgwire
            .worker_observations
            .clone()
    }

    /// Record a completed worker. These counters are independent of engine-wide
    /// WAL and ledger counters, and their native timings are not physical I/O.
    ///
    /// # Panics
    /// Panics if the runtime metrics lock is poisoned.
    #[doc(hidden)]
    pub fn record_pgwire_worker_observation(
        &self,
        operation: &'static str,
        dispatch_to_start: Duration,
        execution: Duration,
        cleanup: Duration,
        observed: Option<PgwireWorkerObservation>,
    ) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        let totals = metrics
            .pgwire
            .worker_observations
            .entry(operation.to_owned())
            .or_default();
        totals.workers = totals.workers.saturating_add(1);
        totals.dispatch_to_start_elapsed_ns = totals
            .dispatch_to_start_elapsed_ns
            .saturating_add(ns(dispatch_to_start));
        totals.operation_elapsed_ns = totals.operation_elapsed_ns.saturating_add(ns(execution));
        totals.cleanup_elapsed_ns = totals.cleanup_elapsed_ns.saturating_add(ns(cleanup));
        let Some(observed) = observed else {
            totals.workers_without_observation =
                totals.workers_without_observation.saturating_add(1);
            return;
        };
        let native = observed.native;
        totals.gates.add(observed.gates);
        totals.post_commit_calls = totals
            .post_commit_calls
            .saturating_add(observed.post_commit_calls);
        totals.post_commit_elapsed_ns = totals
            .post_commit_elapsed_ns
            .saturating_add(observed.post_commit_elapsed_ns);
        totals.native_attempts = totals.native_attempts.saturating_add(native.attempted);
        totals.native_successes = totals.native_successes.saturating_add(native.succeeded);
        totals.native_failures = totals.native_failures.saturating_add(native.failed);
        totals.native_unknown_outcomes = totals
            .native_unknown_outcomes
            .saturating_add(native.outcome_unknown);
        totals.native_primary_attempts = totals
            .native_primary_attempts
            .saturating_add(native.primary_attempts);
        totals.native_column_attempts = totals
            .native_column_attempts
            .saturating_add(native.column_maintenance_attempts);
        totals.native_hash_attempts = totals
            .native_hash_attempts
            .saturating_add(native.hash_maintenance_attempts);
        totals.native_time_series_attempts = totals
            .native_time_series_attempts
            .saturating_add(native.time_series_maintenance_attempts);
        totals.native_buffered_attempts = totals
            .native_buffered_attempts
            .saturating_add(native.local_buffered_attempts);
        totals.native_sync_attempts = totals
            .native_sync_attempts
            .saturating_add(native.local_sync_attempts);
        totals.native_cloud_async_attempts = totals
            .native_cloud_async_attempts
            .saturating_add(native.cloud_async_attempts);
        totals.native_cloud_strict_attempts = totals
            .native_cloud_strict_attempts
            .saturating_add(native.cloud_strict_attempts);
        totals.native_best_effort_attempts = totals
            .native_best_effort_attempts
            .saturating_add(native.best_effort_attempts);
        totals.native_primary_buffered_attempts = totals
            .native_primary_buffered_attempts
            .saturating_add(native.primary_buffered_attempts);
        totals.native_maintenance_barrier_attempts = totals
            .native_maintenance_barrier_attempts
            .saturating_add(native.maintenance_barrier_attempts);
        totals.native_elapsed_ns = totals
            .native_elapsed_ns
            .saturating_add(observed.native_elapsed_ns);
        totals.native_primary_elapsed_ns = totals
            .native_primary_elapsed_ns
            .saturating_add(observed.native_primary_elapsed_ns);
        totals.native_column_elapsed_ns = totals
            .native_column_elapsed_ns
            .saturating_add(observed.native_column_elapsed_ns);
        totals.native_hash_elapsed_ns = totals
            .native_hash_elapsed_ns
            .saturating_add(observed.native_hash_elapsed_ns);
        totals.native_time_series_elapsed_ns = totals
            .native_time_series_elapsed_ns
            .saturating_add(observed.native_time_series_elapsed_ns);
        if let Some(stages) = observed.native_hash_stages {
            totals
                .native_hash_stages
                .get_or_insert_with(Box::default)
                .merge(&stages);
        }
    }
}

fn ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;
    use cassie_storage::adapter::NativeCommitObservation;

    #[test]
    fn should_preserve_the_worker_totals_snapshot_at_its_exchange_boundary() {
        // Arrange
        let runtime = RuntimeState::new(CassieRuntimeLimits::default()).expect("runtime");
        let initial_observation = PgwireWorkerObservation {
            native: NativeCommitObservation {
                attempted: 2,
                succeeded: 2,
                primary_attempts: 1,
                hash_maintenance_attempts: 1,
                ..NativeCommitObservation::default()
            },
            native_primary_elapsed_ns: 5,
            native_hash_elapsed_ns: 7,
            ..PgwireWorkerObservation::default()
        };
        runtime.record_pgwire_worker_observation(
            "execute",
            Duration::from_nanos(3),
            Duration::from_nanos(20),
            Duration::from_nanos(2),
            Some(initial_observation),
        );
        let original_metrics = serde_json::json!(runtime.snapshot().pgwire);

        // Act
        let captured = runtime.pgwire_worker_observations();
        runtime.record_pgwire_worker_observation(
            "execute",
            Duration::ZERO,
            Duration::from_nanos(10),
            Duration::ZERO,
            None,
        );
        runtime.record_pgwire_worker_observation(
            "simple_query",
            Duration::ZERO,
            Duration::from_nanos(9),
            Duration::ZERO,
            None,
        );
        let current = serde_json::json!(runtime.pgwire_worker_observations());

        // Assert
        let captured = serde_json::json!(captured);
        assert_eq!(captured, original_metrics["worker_observations"]);
        assert_eq!(captured["execute"]["workers"], 1);
        assert_eq!(captured["execute"]["native_primary_elapsed_ns"], 5);
        assert_eq!(captured["execute"]["native_hash_elapsed_ns"], 7);
        assert_eq!(
            current,
            serde_json::json!(runtime.snapshot().pgwire)["worker_observations"]
        );
        assert_eq!(current["execute"]["workers"], 2);
        assert_eq!(current["execute"]["workers_without_observation"], 1);
        assert_eq!(current["simple_query"]["workers"], 1);
    }
}
