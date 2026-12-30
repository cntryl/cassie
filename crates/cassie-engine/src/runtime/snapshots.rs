use super::{BTreeMap, Serialize, VectorFilteredSnapshot};

#[derive(Debug, Clone, Serialize, Default)]
pub struct RuntimeSnapshot {
    pub started: bool,
    pub uptime_seconds: u64,
    pub running_queries: u64,
    pub active_operator_workers: u64,
    pub query_admission_permits: u64,
    pub query_admission_rejections: u64,
    pub sql_parse_total: u64,
    pub statement_cache_hits: u64,
    pub statement_cache_misses: u64,
    pub parameter_admission_reuses: u64,
    pub startup_total: u64,
    pub startup_ms_total: u64,
    pub shutdown_total: u64,
    pub catalog_hydration_total: u64,
    pub catalog_hydration_ms_total: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct QuerySnapshot {
    pub count: u64,
    pub latency_ms_total: u64,
    pub rows_returned_total: u64,
    pub errors_total: u64,
    pub errors_by_class: BTreeMap<String, u64>,
    /// Terminal query failures with a typed memory budget origin.
    pub memory_budget_rejections: u64,
    pub current_accounted_memory_bytes: u64,
    pub peak_accounted_memory_bytes: u64,
    /// Effective limit for live accounted requests and retained pgwire memory.
    pub shared_memory_budget_bytes: Option<u64>,
    pub shared_current_accounted_memory_bytes: u64,
    pub shared_peak_accounted_memory_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct RestSnapshot {
    pub active_overflow_connections: u64,
    pub admission_events_total: BTreeMap<String, u64>,
    pub active_blocking_workers: u64,
    pub requests_total: u64,
    pub latency_ms_total: u64,
    pub by_method: BTreeMap<String, u64>,
    pub by_route: BTreeMap<String, u64>,
    pub by_status_class: BTreeMap<String, u64>,
    pub blocking_started_total: BTreeMap<String, u64>,
    pub blocking_completed_total: BTreeMap<String, u64>,
    pub blocking_error_total: BTreeMap<String, u64>,
    pub blocking_join_failed_total: BTreeMap<String, u64>,
    pub blocking_elapsed_ms_total: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PgwireSnapshot {
    pub active_overflow_connections: u64,
    pub admission_events_total: BTreeMap<String, u64>,
    pub active_password_auth_workers: u64,
    #[cfg(feature = "replay-benchmark-observation")]
    pub worker_observations: BTreeMap<String, super::PgwireWorkerTotals>,
    #[cfg(feature = "replay-benchmark-observation")]
    pub query_worker_admission: super::PgwireQueryAdmissionTotals,
    #[cfg(feature = "replay-benchmark-observation")]
    pub wire_cycle_observations: super::PgwireCycleObservations,
    pub active_sessions: u64,
    pub sessions_started_total: u64,
    pub sessions_finished_total: u64,
    pub auth_ok_total: u64,
    pub auth_failed_total: u64,
    pub protocol_errors_total: u64,
    pub simple_queries_total: u64,
    pub extended_queries_total: u64,
    pub prepared_statements: u64,
    pub portals: u64,
    pub messages_total: BTreeMap<String, u64>,
    pub blocking_started_total: BTreeMap<String, u64>,
    pub blocking_completed_total: BTreeMap<String, u64>,
    pub blocking_error_total: BTreeMap<String, u64>,
    pub blocking_join_failed_total: BTreeMap<String, u64>,
    pub blocking_elapsed_ms_total: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ExecutionSnapshot {
    pub count: u64,
    pub latency_ms_total: u64,
    pub candidate_count_total: u64,
    pub result_count_total: u64,
    pub normalized_candidate_count_total: u64,
    pub normalized_fallback_count_total: u64,
    pub prefilter_input_candidate_count_total: u64,
    pub prefilter_filtered_candidate_count_total: u64,
    pub prefilter_fallback_count_total: u64,
    pub prefilter_fallback_reasons: BTreeMap<String, u64>,
    pub ivfflat_executions: u64,
    pub ivfflat_lists_total: u64,
    pub ivfflat_probes_total: u64,
    pub ivfflat_exact_reranks_total: u64,
    pub ivfflat_fallbacks: u64,
    pub hnsw_executions: u64,
    pub hnsw_exact_reranks_total: u64,
    pub hnsw_fallbacks: u64,
    pub last_index_kind: String,
    pub last_fallback_reason: String,
    /// Collection generation the latest successful ANN query observed and
    /// verified before and after its exact rerank.
    pub last_ann_observed_generation: u64,
    /// ANN attempts discarded because the source generation moved mid-query.
    pub ann_stale_attempt_discards_total: u64,
    /// Time the exact path took when an ANN index existed but was not served.
    pub ann_fallback_micros_total: u64,
    pub ann_last_fallback_micros: u64,
    pub retrieval_stage_queries_total: u64,
    pub posting_reads_total: u64,
    pub candidate_row_fetches_total: u64,
    pub scalar_candidate_count_total: u64,
    pub vector_candidate_count_total: u64,
    pub ann_reads_total: u64,
    pub generation_rejections_total: u64,
    pub exact_reranks_total: u64,
    pub truncation_count_total: u64,
    pub candidate_budget_rejections_total: u64,
    pub row_scan_fallback_total: u64,
    pub retrieval_fallback_reasons: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PlanCacheSnapshot {
    pub hits: u64,
    pub misses: u64,
    pub invalidations: u64,
    pub evictions: u64,
    pub entries: u64,
    pub max_entries: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct QueryCacheSnapshot {
    pub l1_hits: u64,
    pub l1_misses: u64,
    pub l2_hits: u64,
    pub l2_misses: u64,
    pub candidate_promotions: u64,
    pub schema_epoch_rejects: u64,
    pub deserialize_rejects: u64,
    pub fulltext_stats_hits: u64,
    pub fulltext_stats_misses: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ExecutionResultCacheSnapshot {
    pub hits: u64,
    pub misses: u64,
    pub bypass_reasons: BTreeMap<String, u64>,
    pub evictions: u64,
    pub entries: u64,
    /// Serialized payload bytes used by the configured cache limit.
    pub bytes: u64,
    /// Live physical payload, key and backing-container capacity reservations.
    pub accounted_retained_bytes: u64,
    pub max_entries: u64,
    pub max_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CardinalitySnapshot {
    pub reads: u64,
    pub writes: u64,
    pub rebuilds: u64,
    pub unavailable: u64,
    pub copy_refresh_submitted: u64,
    pub copy_refresh_coalesced: u64,
    pub copy_refresh_retried: u64,
    pub copy_refresh_refused: u64,
    pub copy_refresh_published: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct FeedbackSnapshot {
    pub hits: u64,
    pub misses: u64,
    pub writes: u64,
    pub evictions: u64,
    pub used: u64,
    pub ignored_disabled: u64,
    pub ignored_missing: u64,
    pub ignored_stale: u64,
    pub ignored_low_confidence: u64,
    pub outliers: u64,
    pub entries: u64,
    pub max_entries: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AdaptiveCandidateSnapshot {
    pub decisions: u64,
    pub initial_budget_total: u64,
    pub feedback_budget_total: u64,
    pub expansions_total: u64,
    pub final_candidate_count_total: u64,
    pub exhausted_total: u64,
    pub limit_errors_total: u64,
    pub plan_decisions: u64,
    pub plan_selected_alternatives: u64,
    pub plan_disabled_total: u64,
    pub plan_guard_passed_total: u64,
    pub plan_guard_failed_total: u64,
    pub plan_candidate_alternatives_total: u64,
    pub last_plan_decision_point: String,
    pub last_plan_base_alternative: String,
    pub last_plan_selected_alternative: String,
    pub last_plan_guard: String,
    pub last_plan_reason: String,
    pub operator_switch_attempts: u64,
    pub operator_switch_successes: u64,
    pub operator_switch_skips: u64,
    pub operator_switch_fallbacks: u64,
    pub last_operator_switch_pair: String,
    pub last_operator_switch_reason: String,
    pub last_operator_switch_state: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct JoinSnapshot {
    pub executions: u64,
    pub merge_joins: u64,
    pub vectorized_joins: u64,
    pub vectorized_fallbacks: u64,
    pub vectorized_spill_fallbacks: u64,
    pub vectorized_batches_total: u64,
    pub vectorized_build_rows_total: u64,
    pub vectorized_probe_rows_total: u64,
    pub last_vectorized_batch_size: u64,
    pub last_vectorized_fallback_reason: String,
    pub scalar_joins: u64,
    pub fallback_joins: u64,
    pub left_input_rows_total: u64,
    pub right_input_rows_total: u64,
    pub matched_rows_total: u64,
    pub output_rows_total: u64,
    pub last_strategy: String,
    pub last_fallback_reason: String,
    pub last_bounded_side_selection_reason: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CoveringIndexSnapshot {
    pub scans: u64,
    pub row_fetches_avoided: u64,
    pub fallback_scans: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ColumnBatchSnapshot {
    pub scans: u64,
    pub row_fetches_avoided: u64,
    pub fallback_scans: u64,
    pub decode_fallbacks: u64,
    pub segments_read: u64,
    pub chunks_read: u64,
    pub physical_bytes_total: u64,
    pub logical_bytes_total: u64,
    pub predicate_values: u64,
    pub selection_density_buckets: [u64; 5],
    pub selected_rows: u64,
    pub materialized_values: u64,
    pub skipped_segments: u64,
    pub row_blob_fetches: u64,
    pub last_fallback_reason: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TimeSeriesSnapshot {
    pub scans: u64,
    pub bucket_native_hits: u64,
    pub fallback_scans: u64,
    pub rows: u64,
    pub buckets_scanned: u64,
    pub buckets_skipped: u64,
    pub index_entries_scanned: u64,
    pub row_point_fetches: u64,
    pub last_index: String,
    pub last_fallback_reason: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AggregateAccelerationSnapshot {
    pub scans: u64,
    pub accelerated_segments: u64,
    pub decoded_fallback_segments: u64,
    pub row_blob_fallbacks: u64,
    pub direct_scans: u64,
    pub direct_row_id_chunks: u64,
    pub direct_materialized_values: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ParallelScanSnapshot {
    pub scans: u64,
    pub fallback_scans: u64,
    pub workers: u64,
    pub shards: u64,
    pub rows: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ParallelScoringSnapshot {
    pub scorings: u64,
    pub fallback_scorings: u64,
    pub workers: u64,
    pub partitions: u64,
    pub rows: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ParallelAggregationSnapshot {
    pub aggregations: u64,
    pub fallback_aggregations: u64,
    pub workers: u64,
    pub partitions: u64,
    pub rows: u64,
    pub groups: u64,
    pub last_fallback_reason: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct RollupSnapshot {
    pub refreshes: u64,
    pub rewrite_hits: u64,
    pub fallback_scans: u64,
    pub stale_fallbacks: u64,
    pub incremental_groups_recomputed: u64,
    pub last_incremental_groups: Vec<RollupGroupSnapshot>,
    pub last_incremental_fallback_reason: String,
    pub last_rollup: String,
    pub last_fallback_reason: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct RollupGroupSnapshot {
    pub device: String,
    pub bucket: String,
    /// Source documents fetched before filtering the complete grouping tuple.
    pub source_documents_read: usize,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ProjectionSnapshot {
    pub replay_batches: u64,
    pub replay_events_applied: u64,
    pub replay_duplicates_skipped: u64,
    pub replay_errors: u64,
    pub write_row_puts: u64,
    pub write_row_deletes: u64,
    pub write_index_puts: u64,
    pub write_index_deletes: u64,
    pub write_metadata_puts: u64,
    pub write_metadata_deletes: u64,
    pub write_duplicate_checks: u64,
    pub write_batch_flushes: u64,
    pub write_rebuild_target_puts: u64,
    pub write_activation_metadata_writes: u64,
    pub materialized_builds: u64,
    pub materialized_refreshes: u64,
    pub version_swaps: u64,
    pub stale_marks: u64,
    pub row_hash_updates: u64,
    pub range_hash_updates: u64,
    pub root_hash_updates: u64,
    pub rebuild_verifications: u64,
    pub rebuild_verification_failures: u64,
    pub integrity_verifications: u64,
    pub integrity_verification_failures: u64,
    pub consistency_exports: u64,
    pub consistency_checks: u64,
    pub consistency_mismatches: u64,
    pub consistency_stale_manifests: u64,
    pub consistency_incompatible_manifests: u64,
    pub mixed_execution_fallbacks: u64,
    pub mixed_execution_optimized: u64,
    pub last_projection: String,
    pub last_error: String,
    pub last_state: String,
    pub last_fallback_reason: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct RetentionSnapshot {
    pub enforcements: u64,
    pub deleted_rows: u64,
    pub skipped_rows: u64,
    pub errors: u64,
    pub last_policy: String,
    pub last_error: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ReadPathSnapshot {
    pub collection_scans: u64,
    pub collection_scan_fields: u64,
    pub collection_scan_rows: u64,
    pub point_lookup_scans: u64,
    pub point_lookup_hits: u64,
    pub point_lookup_misses: u64,
    pub index_seek_scans: u64,
    pub prefix_scans: u64,
    pub range_scans: u64,
    pub ordered_scans: u64,
    pub ordered_rows: u64,
    pub ordered_bounded_scans: u64,
    pub storage_top_k_scans: u64,
    pub keyset_scans: u64,
    pub degraded_offset_scans: u64,
    pub heap_top_k_scans: u64,
    pub column_vector_top_k_scans: u64,
    /// SELECT sources that read only the rows their indexes named.
    pub index_candidate_reads: u64,
    /// Rows those indexes named.
    pub index_candidate_rows: u64,
    /// UPDATE/DELETE statements that fetched only index or identity candidates.
    pub dml_keyed_row_lookups_total: u64,
    /// UPDATE/DELETE statements that scanned the whole target table.
    pub dml_full_scan_total: u64,
    pub last_collection_scan_collection: String,
    pub last_point_lookup_collection: String,
    pub last_point_lookup_hit: bool,
    pub last_index_scan_collection: String,
    pub last_index_scan_index: String,
    pub last_index_scan_mode: String,
    pub last_index_scan_rows: u64,
    pub last_ordered_scan_collection: String,
    pub last_ordered_scan_mode: String,
    /// Scalar index entries returned to graph reads.
    pub graph_index_entries: u64,
    /// Point row reads of graph reads.
    pub graph_row_fetches: u64,
    /// Rows of whole mappings read by graph reads (fallback and unanchored starts).
    pub graph_full_rows: u64,
    /// Pending session changes examined by graph reads.
    pub graph_overlay_changes: u64,
    /// Neighborhoods, vertices and mappings served from the statement cache.
    pub graph_cache_hits: u64,
    /// Edge rows examined during `graph_weighted_paths` validation.
    pub graph_validation_rows: u64,
    /// Time spent validating edge weights before lazy weighted search.
    pub graph_weight_validation_ns: u64,
    /// Time spent in lazy weighted search after complete validation.
    pub graph_weight_search_ns: u64,
    /// Selected mappings validated through a sparse scalar index.
    pub graph_weight_validation_index_probes: u64,
    /// Selected mappings validated by a full controlled read before lazy search.
    pub graph_weight_validation_full_scans: u64,
    /// Distinct edges admitted into graph adjacency (far endpoint existing).
    pub graph_edges_admitted: u64,
    /// Vertex-side neighborhood expansions of lazy graph reads.
    pub graph_neighborhoods_expanded: u64,
    /// Frontier peak (vertices with a fetched neighborhood) of the latest graph read.
    pub graph_last_frontier_peak: u64,
    /// Edge hops each pattern of the latest joined graph read took, in pattern order.
    pub graph_last_branch_expansions: Vec<u64>,
    /// Paths each pattern of the latest joined graph read selected before the join.
    pub graph_last_branch_paths: Vec<u64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct StorageFamilySnapshot {
    pub reads: u64,
    pub writes: u64,
    pub errors: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct StorageSnapshot {
    pub schema: StorageFamilySnapshot,
    pub data: StorageFamilySnapshot,
    pub temp: StorageFamilySnapshot,
    #[serde(rename = "default")]
    pub default_family: StorageFamilySnapshot,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct RuntimeMetricsSnapshot {
    pub runtime: RuntimeSnapshot,
    pub query: QuerySnapshot,
    pub rest: RestSnapshot,
    pub pgwire: PgwireSnapshot,
    pub search: ExecutionSnapshot,
    pub vector: ExecutionSnapshot,
    pub hybrid: ExecutionSnapshot,
    pub storage: StorageSnapshot,
    pub plan_cache: PlanCacheSnapshot,
    pub query_cache: QueryCacheSnapshot,
    pub execution_result_cache: ExecutionResultCacheSnapshot,
    pub cardinality: CardinalitySnapshot,
    pub feedback: FeedbackSnapshot,
    pub adaptive_candidates: AdaptiveCandidateSnapshot,
    pub joins: JoinSnapshot,
    pub covering_indexes: CoveringIndexSnapshot,
    pub column_batches: ColumnBatchSnapshot,
    pub time_series: TimeSeriesSnapshot,
    pub aggregate_acceleration: AggregateAccelerationSnapshot,
    pub parallel_scans: ParallelScanSnapshot,
    pub parallel_scoring: ParallelScoringSnapshot,
    pub parallel_aggregation: ParallelAggregationSnapshot,
    pub rollups: RollupSnapshot,
    pub projections: ProjectionSnapshot,
    pub retention: RetentionSnapshot,
    pub read_paths: ReadPathSnapshot,
    pub vector_filtered: VectorFilteredSnapshot,
}
