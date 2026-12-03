//! Feature-gated, process-wide pgwire worker attribution for benchmark runs.

use std::time::Duration;

use serde::Serialize;

use super::RuntimeState;
use crate::midge::adapter::PgwireWorkerObservation;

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
    pub native_time_series_elapsed_ns: u64,
}

impl RuntimeState {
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
    }
}

fn ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}
