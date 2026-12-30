use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use super::{RuntimeMetricsSnapshot, RuntimeState};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;

#[derive(Debug, Default)]
pub(crate) struct CopyRefreshCounters {
    pub(crate) submitted: AtomicU64,
    pub(crate) coalesced: AtomicU64,
    pub(crate) retried: AtomicU64,
    pub(crate) refused: AtomicU64,
    pub(crate) published: AtomicU64,
}

impl RuntimeState {
    pub fn query_controls(&self, started_at: Instant) -> QueryExecutionControls {
        self.query_controls_with_cancellation(started_at, QueryCancellationHandle::new())
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn snapshot(&self) -> RuntimeMetricsSnapshot {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        let started_at = self.started_at.lock().expect("runtime clock");
        let uptime_seconds = started_at
            .as_ref()
            .map_or(0, |instant| instant.elapsed().as_secs());
        let (current_query_bytes, peak_query_bytes) = self
            .query_memory_observation
            .lock()
            .expect("query memory observation")
            .current_and_peak_bytes();
        metrics.query.peak_accounted_memory_bytes = metrics
            .query
            .peak_accounted_memory_bytes
            .max(peak_query_bytes as u64);
        let mut snapshot = RuntimeMetricsSnapshot {
            runtime: metrics.runtime.clone(),
            query: metrics.query.clone(),
            rest: metrics.rest.clone(),
            pgwire: metrics.pgwire.clone(),
            search: metrics.search.clone(),
            vector: metrics.vector.clone(),
            hybrid: metrics.hybrid.clone(),
            storage: metrics.storage.clone(),
            plan_cache: metrics.plan_cache.clone(),
            query_cache: metrics.query_cache.clone(),
            execution_result_cache: metrics.execution_result_cache.clone(),
            cardinality: metrics.cardinality.clone(),
            feedback: metrics.feedback.clone(),
            adaptive_candidates: metrics.adaptive_candidates.clone(),
            joins: metrics.joins.clone(),
            covering_indexes: metrics.covering_indexes.clone(),
            column_batches: metrics.column_batches.clone(),
            time_series: metrics.time_series.clone(),
            aggregate_acceleration: metrics.aggregate_acceleration.clone(),
            parallel_scans: metrics.parallel_scans.clone(),
            parallel_scoring: metrics.parallel_scoring.clone(),
            parallel_aggregation: metrics.parallel_aggregation.clone(),
            rollups: metrics.rollups.clone(),
            projections: metrics.projections.clone(),
            retention: metrics.retention.clone(),
            read_paths: metrics.read_paths.clone(),
            vector_filtered: metrics.vector_filtered.clone(),
        };
        snapshot.cardinality.copy_refresh_submitted =
            self.copy_refresh.submitted.load(Ordering::Relaxed);
        snapshot.cardinality.copy_refresh_coalesced =
            self.copy_refresh.coalesced.load(Ordering::Relaxed);
        snapshot.cardinality.copy_refresh_retried =
            self.copy_refresh.retried.load(Ordering::Relaxed);
        snapshot.cardinality.copy_refresh_refused =
            self.copy_refresh.refused.load(Ordering::Relaxed);
        snapshot.cardinality.copy_refresh_published =
            self.copy_refresh.published.load(Ordering::Relaxed);
        snapshot.query.current_accounted_memory_bytes = current_query_bytes as u64;
        if let Some(shared) = self.shared_query_memory.as_ref() {
            let current = shared.current_bytes();
            snapshot.query.shared_memory_budget_bytes = Some(shared.budget() as u64);
            snapshot.query.shared_current_accounted_memory_bytes = current as u64;
            snapshot.query.shared_peak_accounted_memory_bytes =
                shared.peak_bytes().max(current) as u64;
        }
        snapshot.runtime.uptime_seconds = uptime_seconds;
        snapshot.runtime.running_queries = metrics.runtime.running_queries;
        snapshot.runtime.active_operator_workers =
            self.active_operator_workers.load(Ordering::Acquire);
        snapshot.pgwire.active_password_auth_workers =
            self.limits
                .max_password_auth_workers
                .max(1)
                .saturating_sub(self.password_auth_workers.available_permits()) as u64;
        snapshot.rest.active_blocking_workers =
            self.limits
                .rest_max_blocking_workers
                .max(1)
                .saturating_sub(self.rest_blocking_workers.available_permits()) as u64;
        snapshot.pgwire.active_overflow_connections =
            self.pgwire_overflow_connections.load(Ordering::Acquire);
        snapshot.rest.active_overflow_connections =
            self.rest_overflow_connections.load(Ordering::Acquire);
        snapshot.plan_cache.entries = self.plan_cache_entry_count() as u64;
        snapshot.plan_cache.max_entries = self.limits.plan_cache_entries as u64;
        let (execution_result_cache_entries, execution_result_cache_bytes) =
            self.execution_result_cache_size();
        snapshot.execution_result_cache.entries = execution_result_cache_entries as u64;
        snapshot.execution_result_cache.bytes = execution_result_cache_bytes as u64;
        snapshot.execution_result_cache.accounted_retained_bytes =
            self.execution_result_cache_retained_bytes() as u64;
        snapshot.execution_result_cache.max_entries =
            self.limits.execution_result_cache_max_entries as u64;
        snapshot.execution_result_cache.max_bytes =
            self.limits.execution_result_cache_max_bytes as u64;
        snapshot.feedback.entries = self.feedback_entry_count() as u64;
        snapshot.feedback.max_entries = self.limits.feedback_entries as u64;
        snapshot
    }
}
