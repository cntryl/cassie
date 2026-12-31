use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::Hash;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cassie_runtime::cache::{ExecutionResultCache, PlanCacheKey};
use serde::{Deserialize, Serialize};

use crate::config::{CassieRuntimeConfigError, CassieRuntimeLimits};
use crate::planner::physical::PhysicalPlan;
use crate::search::analyzer::AnalyzerConfig;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::{error_class, CassieError};

#[path = "runtime/adaptive_metrics.rs"]
mod adaptive_metrics;
#[path = "runtime/admission.rs"]
mod admission;
mod parallel_metrics;
pub use admission::OverflowGuard;
#[doc(hidden)]
pub use admission::PgwireQueryAdmission;
pub(crate) use admission::{PgwireWorkerAdmission, QueryWorkerPermit};
#[path = "runtime/aggregate_pause_guard.rs"]
mod aggregate_pause_guard;
#[path = "runtime/cache_state.rs"]
mod cache_state;
#[path = "runtime/column_batch_metrics.rs"]
pub(crate) mod column_batch_metrics;
#[path = "runtime/controls_state.rs"]
mod controls_state;
#[doc(hidden)]
pub use aggregate_pause_guard::{
    pause_next_query_after_aggregate_input, QueryAggregateTestPauseGuard,
};
#[path = "runtime/statement_work.rs"]
mod statement_work;
pub(crate) use cassie_runtime::controls::StatementWorkCounts;
#[path = "runtime/pgwire_secret_key.rs"]
mod pgwire_secret_key;
#[doc(hidden)]
pub use pgwire_secret_key::{
    PgwireSecretKey, PGWIRE_SECRET_KEY_LONG_BYTES, PGWIRE_SECRET_KEY_MAX_BYTES,
    PGWIRE_SECRET_KEY_MIN_BYTES,
};
#[path = "runtime/dml_metrics.rs"]
mod dml_metrics;
#[path = "runtime/execution_result_cache.rs"]
mod execution_result_cache;
#[path = "runtime/feedback.rs"]
mod feedback;
pub(crate) mod finished_inputs;
#[path = "runtime/fulltext.rs"]
mod fulltext;
#[path = "runtime/helpers.rs"]
mod helpers;
#[path = "runtime/hybrid_metrics.rs"]
mod hybrid_metrics;
#[path = "runtime/join_metrics.rs"]
mod join_metrics;
use cassie_runtime::engine_support::{
    increment_boundary_counter, increment_boundary_latency, increment_bounded_metric,
    REST_METRIC_OVERFLOW_LABEL,
};
#[path = "runtime/operator_feedback_state.rs"]
mod operator_feedback_state;
#[path = "runtime/operator_workers.rs"]
mod operator_workers;
#[doc(hidden)]
pub mod test_sync;
pub(crate) use operator_workers::OperatorWorkerGuard;
#[cfg(feature = "transport-test-hooks")]
#[path = "runtime/pgwire_admission_probe.rs"]
pub(crate) mod pgwire_admission_probe;
#[cfg(feature = "transport-test-hooks")]
#[doc(hidden)]
pub use pgwire_admission_probe::{
    AdmissionCapture, AdmissionCaptureSamples, AdmissionSample, BackendSamples, FeedbackSample,
    LockSample, RequestSample, WorkerSample,
};
#[cfg(feature = "replay-benchmark-observation")]
#[path = "runtime/pgwire_cycle_observation.rs"]
mod pgwire_cycle_observation;
#[cfg(feature = "replay-benchmark-observation")]
#[path = "runtime/pgwire_observation.rs"]
mod pgwire_observation;
#[cfg(feature = "replay-benchmark-observation")]
#[doc(hidden)]
pub use pgwire_cycle_observation::{
    PgwireCycleObservations, PgwireCycleProtocol, PgwireCycleSample,
};
#[path = "runtime/pgwire_state.rs"]
mod pgwire_state;
#[cfg(feature = "replay-benchmark-observation")]
pub use pgwire_observation::{PgwireQueryAdmissionTotals, PgwireWorkerTotals};
#[path = "runtime/projection_metrics.rs"]
mod projection_metrics;
#[path = "runtime/query_cache.rs"]
pub(crate) mod query_cache;
#[path = "runtime/read_path_metrics.rs"]
mod read_path_metrics;
mod search_metrics;
pub use read_path_metrics::GraphReadCounts;
#[path = "runtime/rest_worker_returns.rs"]
mod rest_worker_returns;
#[path = "runtime/retention_metrics.rs"]
mod retention_metrics;
#[path = "runtime/rollup_metrics.rs"]
mod rollup_metrics;
#[path = "runtime/schema_epochs.rs"]
mod schema_epochs;
#[path = "runtime/snapshot_metrics.rs"]
mod snapshot_metrics;
#[path = "runtime/snapshots.rs"]
mod snapshots;
pub(crate) mod statement_cache;
#[path = "runtime/time_series_metrics.rs"]
mod time_series_metrics;
#[path = "runtime/vector_filtered_metrics.rs"]
mod vector_filtered_metrics;
#[path = "runtime/vector_metrics.rs"]
mod vector_metrics;
#[path = "runtime/worker_returns.rs"]
mod worker_returns;
pub(crate) use vector_filtered_metrics::FilteredVectorWork;
pub use vector_filtered_metrics::VectorFilteredSnapshot;

pub(crate) use cassie_storage::operation_stats::ProjectionWriteStats;
pub(crate) use cassie_storage::runtime_feedback::{stable_fingerprint, RuntimeFeedbackMutation};
pub use cassie_storage::runtime_feedback::{RuntimeFeedbackKey, RuntimeFeedbackRecord};

use cassie_runtime::engine_support::{
    adjust_signed, current_time_millis, duration_ms, status_class, touch,
};
#[cfg(test)]
pub(crate) use feedback::predicate_shape_computations;
pub use feedback::RuntimeFeedbackObservation;
pub(crate) use feedback::{
    normalized_feedback_key, observation_is_outlier, recompute_feedback_confidence,
    OperatorFeedbackEstimate, RuntimeFeedbackLookup, RuntimeFeedbackLookupState,
    OPERATOR_FEEDBACK_CONFIDENCE_FLOOR_BPS, OPERATOR_FEEDBACK_MIN_STABLE_SAMPLES,
};
pub use fulltext::{FulltextIndexOptions, FulltextIndexOptionsCacheKey};
pub use helpers::sql_fingerprint;
use helpers::{apply_feedback_observation, prune_feedback_by_age};
pub(crate) use hybrid_metrics::HybridRetrievalDiagnostics;
pub(crate) use join_metrics::VectorizedJoinInputRows;
pub use pgwire_state::PgwireSessionGuard;
#[doc(hidden)]
pub use pgwire_state::{PgwireBackendRegistration, PgwireQueryCancellationGuard};
pub use schema_epochs::RunningQueryGuard;
use schema_epochs::SchemaEpochTracker;
pub use snapshots::*;

#[derive(Debug, Default)]
struct RuntimeFeedbackState {
    entries: HashMap<RuntimeFeedbackKey, RuntimeFeedbackRecord, foldhash::fast::RandomState>,
    order: VecDeque<RuntimeFeedbackKey>,
    pending_deletes: Vec<RuntimeFeedbackKey>,
}

#[derive(Debug, Default)]
struct RuntimeMetricsState {
    runtime: RuntimeSnapshot,
    query: QuerySnapshot,
    rest: RestSnapshot,
    pgwire: PgwireSnapshot,
    search: ExecutionSnapshot,
    vector: ExecutionSnapshot,
    hybrid: ExecutionSnapshot,
    storage: StorageSnapshot,
    plan_cache: PlanCacheSnapshot,
    query_cache: QueryCacheSnapshot,
    execution_result_cache: ExecutionResultCacheSnapshot,
    cardinality: CardinalitySnapshot,
    feedback: FeedbackSnapshot,
    adaptive_candidates: AdaptiveCandidateSnapshot,
    joins: JoinSnapshot,
    covering_indexes: CoveringIndexSnapshot,
    column_batches: ColumnBatchSnapshot,
    time_series: TimeSeriesSnapshot,
    aggregate_acceleration: AggregateAccelerationSnapshot,
    parallel_scans: ParallelScanSnapshot,
    parallel_scoring: ParallelScoringSnapshot,
    parallel_aggregation: ParallelAggregationSnapshot,
    rollups: RollupSnapshot,
    projections: ProjectionSnapshot,
    retention: RetentionSnapshot,
    read_paths: ReadPathSnapshot,
    vector_filtered: VectorFilteredSnapshot,
}

#[derive(Debug, Clone)]
struct L1PlanEntry {
    plan: Arc<PhysicalPlan>,
    durable: bool,
    candidate_expires_at_ms: Option<u64>,
    /// Position in `PlanCacheState::order`; larger is more recent.
    recency: u64,
}

/// Bounded L1 plans. `order` maps each entry's recency tick to its key, so a
/// hit moves one key in `O(log n)` and eviction takes the smallest tick.
#[derive(Debug, Default)]
struct PlanCacheState {
    entries: HashMap<PlanCacheKey, L1PlanEntry, foldhash::fast::RandomState>,
    order: std::collections::BTreeMap<u64, PlanCacheKey>,
    next_recency: u64,
}

#[derive(Debug, Clone)]
pub struct L1PlanHit {
    pub plan: Arc<PhysicalPlan>,
    pub durable: bool,
    pub candidate_expires_at_ms: Option<u64>,
}

#[derive(Debug)]
pub struct RuntimeState {
    pub(crate) copy_refresh: snapshot_metrics::CopyRefreshCounters,
    limits: CassieRuntimeLimits,
    shared_query_memory: Option<cassie_core::request::RequestMemory>,
    pub(crate) finished_inputs: finished_inputs::FinishedInputs,
    metrics: Mutex<RuntimeMetricsState>,
    query_memory_observation: Mutex<cassie_runtime::request::QueryMemoryObservation>,
    plan_cache: Mutex<PlanCacheState>,
    statement_cache: Mutex<statement_cache::StatementCacheState>,
    feedback: Mutex<RuntimeFeedbackState>,
    execution_result_cache: ExecutionResultCache,
    fulltext_index_options: Mutex<HashMap<FulltextIndexOptionsCacheKey, FulltextIndexOptions>>,
    started_at: Mutex<Option<Instant>>,
    schema_epochs: SchemaEpochTracker,
    schema_epoch: AtomicU64,
    data_epoch: AtomicU64,
    index_feedback_epoch: AtomicU64,
    active_query_permits: AtomicU64,
    query_permit_released: tokio::sync::Notify,
    #[cfg(feature = "transport-test-hooks")]
    pub(crate) pgwire_admission_probe: pgwire_admission_probe::AdmissionProbe,
    worker_returns: worker_returns::WorkerReturns,
    active_operator_workers: Arc<AtomicU64>,
    password_auth_workers: Arc<tokio::sync::Semaphore>,
    rest_blocking_workers: Arc<tokio::sync::Semaphore>,
    pgwire_sort_spill_owners: Option<Arc<tokio::sync::Semaphore>>,
    pgwire_overflow_connections: AtomicU64,
    pub(crate) pgwire_transaction_rollbacks: AtomicU64,
    rest_overflow_connections: AtomicU64,
    pgwire_backends: pgwire_state::PgwireBackendRegistry,
    graph_exact_reads: std::sync::atomic::AtomicBool,
}

impl RuntimeState {
    /// # Errors
    /// Returns an error when a semaphore-backed admission limit exceeds the supported range.
    pub fn new(limits: CassieRuntimeLimits) -> Result<Self, CassieRuntimeConfigError> {
        limits.validate_admission_limits()?;
        let shared_query_memory = limits
            .shared_query_memory_budget_bytes
            .map(|budget| cassie_core::request::RequestMemory::new(budget.get()));
        let mut metrics = RuntimeMetricsState::default();
        metrics.plan_cache.max_entries = limits.plan_cache_entries as u64;
        metrics.feedback.max_entries = limits.feedback_entries as u64;
        metrics.execution_result_cache.max_entries =
            limits.execution_result_cache_max_entries as u64;
        metrics.execution_result_cache.max_bytes = limits.execution_result_cache_max_bytes as u64;
        let password_auth_workers = Arc::new(tokio::sync::Semaphore::new(
            limits.max_password_auth_workers.max(1),
        ));
        let rest_blocking_workers = Arc::new(tokio::sync::Semaphore::new(
            limits.rest_max_blocking_workers.max(1),
        ));
        let pgwire_sort_spill_owners = limits
            .pgwire_sort_spill
            .map(|spill| Arc::new(tokio::sync::Semaphore::new(spill.max_owners.get())));
        let finished_inputs = finished_inputs::FinishedInputs::new(&limits);
        Ok(Self {
            copy_refresh: snapshot_metrics::CopyRefreshCounters::default(),
            limits,
            shared_query_memory,
            finished_inputs,
            metrics: Mutex::new(metrics),
            query_memory_observation: Mutex::new(
                cassie_runtime::request::QueryMemoryObservation::default(),
            ),
            plan_cache: Mutex::new(PlanCacheState::default()),
            statement_cache: Mutex::new(statement_cache::StatementCacheState::default()),
            feedback: Mutex::new(RuntimeFeedbackState::default()),
            execution_result_cache: ExecutionResultCache::default(),
            fulltext_index_options: Mutex::new(HashMap::new()),
            started_at: Mutex::new(None),
            schema_epochs: SchemaEpochTracker::default(),
            schema_epoch: AtomicU64::new(0),
            data_epoch: AtomicU64::new(0),
            index_feedback_epoch: AtomicU64::new(0),
            active_query_permits: AtomicU64::new(0),
            query_permit_released: tokio::sync::Notify::new(),
            #[cfg(feature = "transport-test-hooks")]
            pgwire_admission_probe: pgwire_admission_probe::AdmissionProbe::default(),
            worker_returns: worker_returns::WorkerReturns::default(),
            active_operator_workers: Arc::new(AtomicU64::new(0)),
            password_auth_workers,
            rest_blocking_workers,
            pgwire_sort_spill_owners,
            pgwire_overflow_connections: AtomicU64::new(0),
            pgwire_transaction_rollbacks: AtomicU64::new(0),
            rest_overflow_connections: AtomicU64::new(0),
            pgwire_backends: pgwire_state::PgwireBackendRegistry::default(),
            graph_exact_reads: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Count transactions retired by rollback on this server's pgwire sessions.
    #[doc(hidden)]
    #[must_use]
    pub fn pgwire_transaction_rollbacks(&self) -> u64 {
        self.pgwire_transaction_rollbacks.load(Ordering::Relaxed)
    }

    pub fn limits(&self) -> CassieRuntimeLimits {
        self.limits.clone()
    }

    #[doc(hidden)]
    pub const fn pgwire_log_statement_failures(&self) -> bool {
        self.limits.pgwire_log_statement_failures.is_enabled()
    }

    /// Admits a spill owner for this instance. Fitting queries need no permit.
    ///
    /// # Errors
    /// Returns a resource error if all configured owners are still retained.
    #[doc(hidden)]
    pub fn try_acquire_pgwire_sort_spill(
        &self,
    ) -> Result<Option<tokio::sync::OwnedSemaphorePermit>, CassieError> {
        self.pgwire_sort_spill_owners
            .as_ref()
            .map(|owners| {
                Arc::clone(owners).try_acquire_owned().map_err(|_| {
                    CassieError::ResourceLimit(
                        "pgwire sort spill instance owner limit reached".into(),
                    )
                })
            })
            .transpose()
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn mark_started(&self) {
        let mut started_at = self.started_at.lock().expect("runtime clock");
        if started_at.is_none() {
            *started_at = Some(Instant::now());
        }
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn mark_shutdown(&self) {
        let mut started_at = self.started_at.lock().expect("runtime clock");
        *started_at = None;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_startup(&self, elapsed: Duration) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.runtime.started = true;
        metrics.runtime.startup_total += 1;
        metrics.runtime.startup_ms_total += duration_ms(elapsed);
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_shutdown(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.runtime.started = false;
        metrics.runtime.shutdown_total += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_catalog_hydration(&self, elapsed: Duration) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.runtime.catalog_hydration_total += 1;
        metrics.runtime.catalog_hydration_ms_total += duration_ms(elapsed);
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_sql_parse(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.runtime.sql_parse_total += 1;
    }

    fn record_parameter_admission_reuse(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.runtime.parameter_admission_reuses += 1;
    }

    fn record_statement_cache_lookup(&self, hit: bool) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        if hit {
            metrics.runtime.statement_cache_hits += 1;
        } else {
            metrics.runtime.statement_cache_misses += 1;
        }
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_success(&self, elapsed: Duration, rows: usize) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query.count += 1;
        metrics.query.latency_ms_total += duration_ms(elapsed);
        metrics.query.rows_returned_total += rows as u64;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_error(&self, elapsed: Duration, error: &CassieError) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query.count += 1;
        metrics.query.latency_ms_total += duration_ms(elapsed);
        metrics.query.errors_total += 1;
        if matches!(error, CassieError::HeapDecodeMemoryBudget { .. }) {
            metrics.query.memory_budget_rejections += 1;
        }
        *metrics
            .query
            .errors_by_class
            .entry(error_class(error).to_string())
            .or_insert(0) += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_rest_request(&self, method: &str, route: &str, status: u16, elapsed: Duration) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.rest.requests_total += 1;
        metrics.rest.latency_ms_total += duration_ms(elapsed);
        let method = match method {
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" => method,
            _ => REST_METRIC_OVERFLOW_LABEL,
        };
        increment_bounded_metric(&mut metrics.rest.by_method, method);
        increment_bounded_metric(&mut metrics.rest.by_route, route);
        *metrics
            .rest
            .by_status_class
            .entry(status_class(status))
            .or_insert(0) += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_auth_ok(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.pgwire.auth_ok_total += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_auth_failed(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.pgwire.auth_failed_total += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_protocol_error(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.pgwire.protocol_errors_total += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_simple_query(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.pgwire.simple_queries_total += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_extended_query(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.pgwire.extended_queries_total += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_prepared_delta(&self, delta: isize) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        adjust_signed(&mut metrics.pgwire.prepared_statements, delta);
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_portal_delta(&self, delta: isize) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        adjust_signed(&mut metrics.pgwire.portals, delta);
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_message(&self, message: &str) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        *metrics
            .pgwire
            .messages_total
            .entry(message.to_ascii_lowercase())
            .or_insert(0) += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_boundary_started(&self, operation: &str) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        increment_boundary_counter(&mut metrics.pgwire.blocking_started_total, operation);
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_boundary_completed(&self, operation: &str, elapsed: Duration) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        increment_boundary_counter(&mut metrics.pgwire.blocking_completed_total, operation);
        increment_boundary_latency(
            &mut metrics.pgwire.blocking_elapsed_ms_total,
            operation,
            elapsed,
        );
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_boundary_error(&self, operation: &str, elapsed: Duration) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        increment_boundary_counter(&mut metrics.pgwire.blocking_error_total, operation);
        increment_boundary_latency(
            &mut metrics.pgwire.blocking_elapsed_ms_total,
            operation,
            elapsed,
        );
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_pgwire_boundary_join_failed(&self, operation: &str, elapsed: Duration) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        increment_boundary_counter(&mut metrics.pgwire.blocking_join_failed_total, operation);
        increment_boundary_latency(
            &mut metrics.pgwire.blocking_elapsed_ms_total,
            operation,
            elapsed,
        );
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_rest_boundary_started(&self, operation: &str) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        increment_boundary_counter(&mut metrics.rest.blocking_started_total, operation);
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_rest_boundary_completed(&self, operation: &str, elapsed: Duration) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        increment_boundary_counter(&mut metrics.rest.blocking_completed_total, operation);
        increment_boundary_latency(
            &mut metrics.rest.blocking_elapsed_ms_total,
            operation,
            elapsed,
        );
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_rest_boundary_error(&self, operation: &str, elapsed: Duration) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        increment_boundary_counter(&mut metrics.rest.blocking_error_total, operation);
        increment_boundary_latency(
            &mut metrics.rest.blocking_elapsed_ms_total,
            operation,
            elapsed,
        );
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_rest_boundary_join_failed(&self, operation: &str, elapsed: Duration) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        increment_boundary_counter(&mut metrics.rest.blocking_join_failed_total, operation);
        increment_boundary_latency(
            &mut metrics.rest.blocking_elapsed_ms_total,
            operation,
            elapsed,
        );
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    /// Records one search execution engine-wide and for the statement that ran it.
    pub fn record_search_execution(
        &self,
        controls: &QueryExecutionControls,
        elapsed: Duration,
        candidates: usize,
        results: usize,
    ) {
        controls.statement_work().record_search(candidates, results);
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.search.count += 1;
        metrics.search.latency_ms_total += duration_ms(elapsed);
        metrics.search.candidate_count_total += candidates as u64;
        metrics.search.result_count_total += results as u64;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    /// Records one vector execution engine-wide and for the statement that ran it.
    pub fn record_vector_execution(
        &self,
        controls: &QueryExecutionControls,
        elapsed: Duration,
        candidates: usize,
        results: usize,
    ) {
        controls.statement_work().record_search(candidates, results);
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.vector.count += 1;
        metrics.vector.latency_ms_total += duration_ms(elapsed);
        metrics.vector.candidate_count_total += candidates as u64;
        metrics.vector.result_count_total += results as u64;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_vector_normalization_usage(
        &self,
        normalized_candidates: usize,
        fallback_candidates: usize,
    ) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.vector.normalized_candidate_count_total += normalized_candidates as u64;
        metrics.vector.normalized_fallback_count_total += fallback_candidates as u64;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_vector_prefilter_usage(
        &self,
        input_candidates: usize,
        filtered_candidates: usize,
        fallback_reason: Option<&str>,
    ) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.vector.prefilter_input_candidate_count_total += input_candidates as u64;
        metrics.vector.prefilter_filtered_candidate_count_total += filtered_candidates as u64;
        if let Some(reason) = fallback_reason {
            metrics.vector.prefilter_fallback_count_total += 1;
            *metrics
                .vector
                .prefilter_fallback_reasons
                .entry(reason.to_string())
                .or_insert(0) += 1;
        }
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    /// Records one hybrid execution engine-wide and for the statement that ran it.
    pub fn record_hybrid_execution(
        &self,
        controls: &QueryExecutionControls,
        elapsed: Duration,
        candidates: usize,
        results: usize,
    ) {
        controls.statement_work().record_search(candidates, results);
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.hybrid.count += 1;
        metrics.hybrid.latency_ms_total += duration_ms(elapsed);
        metrics.hybrid.candidate_count_total += candidates as u64;
        metrics.hybrid.result_count_total += results as u64;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_hybrid_prefilter_usage(
        &self,
        input_candidates: usize,
        filtered_candidates: usize,
        fallback_reason: Option<&str>,
    ) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.hybrid.prefilter_input_candidate_count_total += input_candidates as u64;
        metrics.hybrid.prefilter_filtered_candidate_count_total += filtered_candidates as u64;
        if let Some(reason) = fallback_reason {
            metrics.hybrid.prefilter_fallback_count_total += 1;
            *metrics
                .hybrid
                .prefilter_fallback_reasons
                .entry(reason.to_string())
                .or_insert(0) += 1;
        }
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_hybrid_row_scan_fallback(&self, reason: &str) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.hybrid.row_scan_fallback_total += 1;
        increment_boundary_counter(&mut metrics.hybrid.retrieval_fallback_reasons, reason);
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_hybrid_budget_rejection(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.hybrid.truncation_count_total += 1;
        metrics.hybrid.candidate_budget_rejections_total += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_storage_access(&self, family: &str, write: bool, success: bool) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        let family = family.to_ascii_lowercase();
        let counters = match family.as_str() {
            "schema" => &mut metrics.storage.schema,
            "data" => &mut metrics.storage.data,
            "temp" => &mut metrics.storage.temp,
            _ => &mut metrics.storage.default_family,
        };

        if write {
            counters.writes += 1;
        } else {
            counters.reads += 1;
        }

        if !success {
            counters.errors += 1;
        }
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_plan_cache_hit(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.plan_cache.hits += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_plan_cache_miss(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.plan_cache.misses += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_cache_l1_hit(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query_cache.l1_hits += 1;
        metrics.plan_cache.hits += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_cache_l1_miss(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query_cache.l1_misses += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_cache_l2_hit(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query_cache.l2_hits += 1;
        metrics.plan_cache.hits += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_cache_l2_miss(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query_cache.l2_misses += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_cache_compile_miss(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.plan_cache.misses += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_cache_promotion(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query_cache.candidate_promotions += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_cache_schema_epoch_reject(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query_cache.schema_epoch_rejects += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_cache_deserialize_reject(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query_cache.deserialize_rejects += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_cache_fulltext_stats_hit(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query_cache.fulltext_stats_hits += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_query_cache_fulltext_stats_miss(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.query_cache.fulltext_stats_misses += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_cardinality_read(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.cardinality.reads += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_cardinality_write(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.cardinality.writes += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_cardinality_rebuild(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.cardinality.rebuilds += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_cardinality_unavailable(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.cardinality.unavailable += 1;
    }

    fn record_feedback_hit(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.feedback.hits += 1;
    }

    fn record_feedback_miss(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.feedback.misses += 1;
    }

    fn record_feedback_write(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.feedback.writes += 1;
    }

    fn record_feedback_eviction(&self, evictions: u64) {
        if evictions == 0 {
            return;
        }

        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.feedback.evictions += evictions;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_plan_cache_invalidation(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.plan_cache.invalidations += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_plan_cache_eviction(&self, evictions: u64) {
        if evictions == 0 {
            return;
        }

        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.plan_cache.evictions += evictions;
    }

    pub fn schema_epoch(&self) -> u64 {
        self.schema_epoch.load(Ordering::SeqCst)
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn set_schema_epoch(&self, schema_epoch: u64) {
        // Monotonic: a late, lower publication from a concurrent bump must not regress it.
        if self.schema_epoch.fetch_max(schema_epoch, Ordering::SeqCst) >= schema_epoch {
            return;
        }
        self.fulltext_index_options
            .lock()
            .expect("fulltext index options")
            .clear();
        self.clear_feedback();
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn fulltext_index_options_lookup(
        &self,
        key: &FulltextIndexOptionsCacheKey,
    ) -> Option<FulltextIndexOptions> {
        self.fulltext_index_options
            .lock()
            .expect("fulltext index options")
            .get(key)
            .cloned()
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn store_fulltext_index_options(
        &self,
        key: FulltextIndexOptionsCacheKey,
        options: FulltextIndexOptions,
    ) {
        self.fulltext_index_options
            .lock()
            .expect("fulltext index options")
            .insert(key, options);
    }
}
