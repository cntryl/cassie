use std::future::{ready, Ready};
use std::path::PathBuf;

use cassie::app::CassieError;
use cassie::midge::adapter::{RowHashRecord, StorageFamily, StoredHashState};
use cassie::types::Value;

use super::context::{
    reopen_scaling_query_context_now, scaling_query_disk_context_now, usize_mod_i64, BenchContext,
};
use super::document_batches::bench_document_write_batch_ranges;
use super::join_context::{
    DENSE_STREAM_BENCHMARK_BATCH_SIZE, DENSE_STREAM_BENCHMARK_QUERY_MEMORY_BYTES,
};
use super::scaling::{
    assert_scaling_resource_bounds, assert_scaling_resource_bounds_with_memory_limit,
};

pub const SIMPLE_SCALING_SQL: &str = "SELECT id, title FROM bench_documents WHERE _id = $1";
pub const MIXED_DIRECTION_SCALING_SQL: &str =
    "SELECT _id AS id FROM bench_documents ORDER BY score DESC, _id ASC LIMIT 50";
pub const EXPRESSION_INDEX_SCALING_SQL: &str =
    "SELECT id FROM bench_documents WHERE lower(title) = $1 LIMIT 50";
pub const EXPRESSION_INDEX_RANGE_SCALING_SQL: &str =
    "SELECT id FROM bench_documents WHERE lower(title) >= $1 AND lower(title) < $2 LIMIT 50";
pub const EXPRESSION_INDEX_ORDER_SCALING_SQL: &str =
    "SELECT id FROM bench_documents ORDER BY lower(title) ASC LIMIT 50";
pub const WINDOW_FRAME_SCALING_SQL: &str = "SELECT status, score, first_value(score) OVER (PARTITION BY status ORDER BY score ROWS BETWEEN 3 PRECEDING AND 3 FOLLOWING) AS first_score, last_value(score) OVER (PARTITION BY status ORDER BY score ROWS BETWEEN 3 PRECEDING AND 3 FOLLOWING) AS last_score FROM bench_documents ORDER BY status, score, id";
pub const LEFT_JOIN_SCALING_SQL: &str = "SELECT bench_join_users.name, bench_join_orders.total FROM bench_join_users LEFT JOIN bench_join_orders ON bench_join_users.user_key = bench_join_orders.order_user_key LIMIT 50";
pub const INNER_JOIN_2_SCALING_SQL: &str = "SELECT bench_join_users.name, bench_join_orders.total FROM bench_join_users JOIN bench_join_orders ON bench_join_users.user_key = bench_join_orders.order_user_key LIMIT 2";
pub const INNER_JOIN_50_SCALING_SQL: &str = "SELECT bench_join_users.name, bench_join_orders.total FROM bench_join_users JOIN bench_join_orders ON bench_join_users.user_key = bench_join_orders.order_user_key LIMIT 50";
pub const SPARSE_JOIN_SCALING_SQL: &str = "SELECT bench_sparse_users.name, bench_sparse_orders.total FROM bench_sparse_users JOIN bench_sparse_orders ON bench_sparse_users.user_key = bench_sparse_orders.order_user_key LIMIT 50";
pub const DENSE_JOIN_SCALING_SQL: &str = "SELECT bench_dense_users.name, bench_dense_orders.total FROM bench_dense_users JOIN bench_dense_orders ON bench_dense_users.user_key = bench_dense_orders.order_user_key LIMIT 2";
pub const LATE_MATCH_JOIN_SCALING_SQL: &str = "SELECT bench_late_users.name, bench_late_orders.total FROM bench_late_users JOIN bench_late_orders ON bench_late_users.user_key = bench_late_orders.order_user_key LIMIT 50";
pub const FANOUT_JOIN_SCALING_SQL: &str = "SELECT bench_fanout_users.name, bench_fanout_orders.total FROM bench_fanout_users JOIN bench_fanout_orders ON bench_fanout_users.user_key = bench_fanout_orders.order_user_key LIMIT 500";

pub fn query_scaling_disk_context(
    label: &str,
    dataset_rows: usize,
    aggregation_workers: usize,
    prepare_joins: bool,
) -> Ready<Result<BenchContext, CassieError>> {
    let context = scaling_query_disk_context_now(label, dataset_rows, aggregation_workers)
        .and_then(|context| {
            if prepare_joins {
                super::join_context::prepare_scaling_join_collections(&context, dataset_rows)?;
            }
            Ok(context)
        });
    ready(context)
}

pub struct QueryScalingFixture {
    data_dir: PathBuf,
    expected_rows: usize,
    cleaned: bool,
}

impl QueryScalingFixture {
    #[must_use]
    pub fn close(context: BenchContext, expected_rows: usize) -> Self {
        assert_fixture_boundaries(&context, expected_rows);
        let data_dir = context.data_dir.clone();
        context.cassie.shutdown();
        drop(context);
        Self {
            data_dir,
            expected_rows,
            cleaned: false,
        }
    }

    /// Reopens the one persisted fixture with a different worker profile.
    ///
    /// # Errors
    ///
    /// Returns an error when the persisted database cannot be reopened.
    pub fn reopen(&self, workers: usize) -> Result<BenchContext, CassieError> {
        let context = reopen_scaling_query_context_now(
            self.data_dir.clone(),
            self.expected_rows,
            workers,
            super::context::ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES,
            1_024,
        )?;
        assert_fixture_boundaries(&context, self.expected_rows);
        Ok(context)
    }

    /// Reopens the same storage with the dense-stream selection profile.
    ///
    /// # Errors
    ///
    /// Returns an error when the persisted database cannot be reopened.
    pub fn reopen_dense_stream(&self) -> Result<BenchContext, CassieError> {
        let context = reopen_scaling_query_context_now(
            self.data_dir.clone(),
            self.expected_rows,
            1,
            DENSE_STREAM_BENCHMARK_QUERY_MEMORY_BYTES,
            DENSE_STREAM_BENCHMARK_BATCH_SIZE,
        )?;
        assert_fixture_boundaries(&context, self.expected_rows);
        Ok(context)
    }

    /// Removes the persisted benchmark fixture.
    ///
    /// # Errors
    ///
    /// Returns an error when the fixture cannot be removed.
    pub fn cleanup(mut self) -> Result<(), CassieError> {
        self.remove_data_dir()
            .map_err(|error| CassieError::Execution(error.to_string()))
    }

    fn remove_data_dir(&mut self) -> std::io::Result<()> {
        if self.data_dir.is_dir() {
            std::fs::remove_dir_all(&self.data_dir)?;
        } else if self.data_dir.exists() {
            std::fs::remove_file(&self.data_dir)?;
        }
        self.cleaned = true;
        Ok(())
    }
}

impl Drop for QueryScalingFixture {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = self.remove_data_dir();
        }
    }
}

pub fn execute_legacy_query(
    context: &BenchContext,
    sql: &str,
    params: Vec<Value>,
    expected_rows: usize,
) -> usize {
    execute_legacy_query_with(context, sql, params, expected_rows, |_| {})
}

fn execute_legacy_query_with(
    context: &BenchContext,
    sql: &str,
    params: Vec<Value>,
    expected_rows: usize,
    check_rows: impl FnOnce(&[Vec<Value>]),
) -> usize {
    let result = context
        .cassie
        .execute_sql(&context.session, sql, params)
        .expect("execute legacy scaling query");
    assert_eq!(
        result.rows().len(),
        expected_rows,
        "legacy scaling query cardinality"
    );
    check_rows(result.rows());
    assert_scaling_resource_bounds(context);
    std::hint::black_box(result.rows().len())
}

pub fn prepare_recursive_cte_scaling(context: &BenchContext) {
    if context.cassie.catalog.exists("recursive_cte_fanout") {
        return;
    }
    context
        .cassie
        .execute_sql(
            &context.session,
            "CREATE TABLE recursive_cte_fanout (n INT)",
            vec![],
        )
        .expect("create recursive CTE scaling table");
    for _ in 0..10 {
        context
            .cassie
            .execute_sql(
                &context.session,
                "INSERT INTO recursive_cte_fanout (n) VALUES ($1)",
                vec![Value::Int64(1)],
            )
            .expect("seed recursive CTE scaling table");
    }
}

pub fn execute_legacy_join_query(
    context: &BenchContext,
    workload: &str,
    sql: &str,
    expected_rows: usize,
) -> usize {
    let before = context.cassie.metrics();
    let rows = execute_legacy_query_with(context, sql, vec![], expected_rows, |rows| {
        if workload == "vectorized_late_match_inner_join" {
            assert_late_match_rows(rows);
        }
    });
    let after = context.cassie.metrics();
    assert!(
        metric_delta(&before, &after, "joins", "vectorized_joins") > 0,
        "legacy join scaling query must use the vectorized join"
    );
    assert_eq!(
        metric_delta(&before, &after, "joins", "vectorized_fallbacks"),
        0,
        "legacy join scaling query must not fall back"
    );
    assert_legacy_join_variant(&before, &after, workload);
    rows
}

pub fn assert_legacy_join_preflight(
    context: &BenchContext,
    workload: &str,
    sql: &str,
    expected_rows: usize,
) {
    let (user_range, key_stride, one_order) = match workload {
        "vectorized_left_join_limited" => (100_000, 1, false),
        "vectorized_streaming_inner_join" => (50, 1, false),
        "vectorized_fanout_inner_join" => (100_000 / 3, 10, true),
        _ => return,
    };
    // The fixtures have decimal row IDs. These queries expose the native
    // traversal prefix, which orders those IDs as text.
    let mut users = (0..user_range)
        .step_by(key_stride)
        .map(|user| (format!("user-{user}"), user))
        .collect::<Vec<_>>();
    users.sort_unstable();
    let expected = users
        .into_iter()
        .take(expected_rows)
        .map(|(name, user)| {
            let order = if one_order { 0 } else { user };
            vec![Value::String(name), Value::Int64(usize_mod_i64(order, 100))]
        })
        .collect::<Vec<_>>();
    execute_legacy_query_with(context, sql, vec![], expected_rows, |rows| {
        assert_eq!(rows, expected, "exact result rows for {workload}");
    });
}

fn assert_legacy_join_variant(
    before: &serde_json::Value,
    after: &serde_json::Value,
    workload: &str,
) {
    let build_rows = metric_delta(before, after, "joins", "vectorized_build_rows_total");
    let probe_rows = metric_delta(before, after, "joins", "vectorized_probe_rows_total");
    let index_seeks = metric_delta(before, after, "read_paths", "index_seek_scans");
    let last_collection = after["read_paths"]["last_collection_scan_collection"]
        .as_str()
        .unwrap_or_default();
    let last_index_collection = after["read_paths"]["last_index_scan_collection"]
        .as_str()
        .unwrap_or_default();
    let selection_reason = after["joins"]["last_bounded_side_selection_reason"]
        .as_str()
        .unwrap_or_default();
    match workload {
        "vectorized_left_join_limited" => {
            assert!(
                build_rows > 0 && probe_rows > 0,
                "bounded left join must build and probe"
            );
            assert_eq!(index_seeks, 0, "bounded left join must scan its sources");
        }
        "vectorized_streaming_inner_join" => {
            assert_eq!(
                build_rows, 50,
                "streaming join must build the sparse source"
            );
            assert_eq!(index_seeks, 0, "streaming join must scan its sources");
            assert!(
                last_collection.ends_with("bench_sparse_users"),
                "streaming join must scan the large left source: {last_collection}"
            );
        }
        "vectorized_dense_streaming_inner_join" => {
            assert_eq!(
                selection_reason, "dense_stream_preemptive_temp_budget",
                "dense join must select the accounted dense-stream path"
            );
            assert_eq!(build_rows, 2, "dense join must read two right rows");
            assert_eq!(probe_rows, 1, "dense join must probe one left row");
            assert_eq!(index_seeks, 0, "dense join must scan its sources");
            assert_eq!(
                metric_delta(before, after, "read_paths", "collection_scan_rows"),
                3,
                "dense join must stop after three source rows"
            );
            assert!(
                after["query"]["peak_accounted_memory_bytes"]
                    .as_u64()
                    .expect("dense join query-memory peak")
                    <= u64::try_from(DENSE_STREAM_BENCHMARK_QUERY_MEMORY_BYTES)
                        .expect("dense join query-memory bound should fit u64"),
                "dense join exceeded its query-memory profile"
            );
        }
        "vectorized_indexed_inner_join" => {
            assert!(
                index_seeks > 0,
                "indexed-left join must seek the left index"
            );
            assert!(
                last_index_collection.ends_with("bench_join_users"),
                "indexed-left join selected the wrong index source: {last_index_collection}"
            );
        }
        "vectorized_right_indexed_inner_join" => {
            assert!(
                index_seeks > 0,
                "indexed-right join must seek the right index"
            );
            assert!(
                last_index_collection.ends_with("bench_join_orders"),
                "indexed-right join selected the wrong index source: {last_index_collection}"
            );
        }
        "vectorized_late_match_inner_join" => {
            assert_eq!(
                selection_reason, "left_build_bounded_row_count_probe",
                "late-match join must use the bounded row-count probe"
            );
            assert_eq!(build_rows, 50, "late-match join must build the left side");
            assert_eq!(probe_rows, 100_000, "the final right row is a match");
            assert_eq!(index_seeks, 0, "late-match join must scan its sources");
            assert_eq!(
                metric_delta(before, after, "read_paths", "collection_scan_rows"),
                100_500,
                "late-match source work includes bounded count and sample passes"
            );
        }
        "vectorized_fanout_inner_join" => {
            assert_eq!(
                selection_reason, "left_build_fanout_stats",
                "fanout join must use the fixture's exact join-key cardinalities"
            );
            assert_eq!(
                build_rows,
                100_000 / 3,
                "fanout join must build the smaller left side"
            );
            assert_eq!(
                probe_rows, 1,
                "the first right row supplies the output window"
            );
            assert_eq!(index_seeks, 0, "fanout join must scan its sources");
            assert!(
                last_collection.ends_with("bench_fanout_orders"),
                "fanout join must stream the right source: {last_collection}"
            );
        }
        other => panic!("unsupported legacy join scaling workload '{other}'"),
    }
}

// The final fifty order IDs are consecutive in native traversal order at 100k.
fn assert_late_match_rows(rows: &[Vec<Value>]) {
    for (user, row) in rows.iter().enumerate() {
        assert_eq!(
            row.as_slice(),
            [
                Value::String(format!("user-{user}")),
                Value::Int64(usize_mod_i64(99_950 + user, 100)),
            ],
            "late-match join selected the wrong row"
        );
    }
}

pub fn prepare_fulltext_warm_state(context: &BenchContext) {
    let rows = execute_legacy_query(
        context,
        super::scaling::FULLTEXT_SCALING_SQL,
        super::scaling::fulltext_scaling_params(),
        20,
    );
    assert_eq!(rows, 20, "full-text warm-state cardinality");
}

pub fn prepare_projection_lifecycle(context: &BenchContext) {
    let result = context
        .cassie
        .execute_sql(
            &context.session,
            "CREATE MATERIALIZED PROJECTION IF NOT EXISTS bench_projection AS SELECT score FROM bench_documents",
            vec![],
        )
        .expect("prepare scaling projection");
    assert_eq!(
        result.command(),
        "CREATE MATERIALIZED PROJECTION",
        "projection setup creation must complete"
    );
}

pub fn prepare_projection_repair(context: &BenchContext) {
    let metadata = context
        .cassie
        .catalog
        .get_materialized_projection("bench_projection")
        .expect("scaling projection metadata");
    let active_version = metadata
        .active_version
        .as_deref()
        .expect("scaling projection active version");
    let output_collection = &metadata
        .versions
        .iter()
        .find(|version| version.version_id == active_version)
        .expect("scaling projection active version metadata")
        .output_collection;
    let mut row_hash = context
        .cassie
        .midge
        .list_row_hashes(output_collection)
        .expect("scaling projection row hashes")
        .into_iter()
        .next()
        .expect("scaling projection row hash");
    let row_hash_key = context
        .cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, b"")
        .expect("scan scaling projection row hash")
        .into_iter()
        .find_map(|(key, value)| {
            let record = serde_json::from_slice::<RowHashRecord>(&value).ok()?;
            (record.collection == *output_collection && record.row_id == row_hash.row_id)
                .then_some(key)
        })
        .expect("scaling projection row hash key");
    row_hash.state = StoredHashState::Stale;
    let mut tx = context
        .cassie
        .midge
        .data_tx(cntryl_midge::TransactionMode::ReadWrite)
        .expect("open scaling projection corruption transaction");
    tx.put(
        row_hash_key,
        serde_json::to_vec(&row_hash).expect("encode corrupted scaling projection row hash"),
        None,
    )
    .expect("write corrupted scaling projection row hash");
    tx.commit(cntryl_midge::WriteOptions::sync())
        .expect("commit corrupted scaling projection row hash");
    let verification = context
        .cassie
        .execute_sql(
            &context.session,
            "VERIFY PROJECTION bench_projection MODE hashes_only",
            vec![],
        )
        .expect("prepare scaling projection repair report");
    assert_eq!(
        verification.rows()[0][0],
        Value::String("failed".to_string()),
        "projection repair setup must retain a failed integrity report"
    );
}

pub fn projection_repair_existing(context: &BenchContext) -> Ready<usize> {
    let result = context
        .cassie
        .execute_sql(
            &context.session,
            "REPAIR PROJECTION bench_projection SCOPE row",
            vec![],
        )
        .expect("repair existing scaling projection");
    assert_scaling_resource_bounds(context);
    assert_eq!(result.command(), "REPAIR PROJECTION");
    assert_eq!(result.rows()[0][0], Value::String("completed".to_string()));
    assert_eq!(result.rows()[0][7], Value::String("verified".to_string()));
    ready(std::hint::black_box(result.rows().len()))
}

pub fn prepare_time_series_lifecycle_context(
    context: &BenchContext,
    dataset_rows: usize,
) -> BenchContext {
    const COLLECTION: &str = "bench_time_series_events";
    if !context.cassie.catalog.exists(COLLECTION) {
        context
            .cassie
            .execute_sql(
                &context.session,
                "CREATE TABLE bench_time_series_events (tenant TEXT, event_at TIMESTAMP, amount INT, status TEXT)",
                vec![],
            )
            .expect("create scaling time-series collection");
        for statement in [
            "CREATE INDEX bench_time_series_time_idx ON bench_time_series_events USING time_series (event_at) WITH (bucket_width = '1 hour', partition_by = tenant)",
            "CREATE ROLLUP bench_time_series_hourly ON bench_time_series_events USING time_bucket('1 hour', event_at) GROUP BY tenant AGGREGATES COUNT(*) AS total, SUM(amount) AS amount_sum",
            "CREATE RETENTION POLICY bench_time_series_retention ON bench_time_series_events USING event_at RETAIN FOR '2 days'",
        ] {
            context
                .cassie
                .execute_sql(&context.session, statement, vec![])
                .expect("prepare scaling time-series metadata");
        }
        let tenants = ["tenant-a", "tenant-b", "tenant-c", "tenant-d"];
        for range in bench_document_write_batch_ranges(dataset_rows) {
            let start = range.start;
            let end = range.end;
            let documents = range
                .map(|index| {
                    let day = 9 + ((index / 24) % 7);
                    let hour = index % 24;
                    (
                        Some(format!("ts-doc-{index}")),
                        serde_json::json!({
                            "tenant": tenants[index % tenants.len()],
                            "event_at": format!("2026-01-{day:02}T{hour:02}:00:00Z"),
                            "amount": i64::try_from(index % 100).expect("amount should fit i64"),
                            "status": if index % 2 == 0 { "open" } else { "closed" },
                        }),
                    )
                })
                .collect::<Vec<_>>();
            context
                .cassie
                .midge
                .put_fresh_time_series_documents(COLLECTION, documents)
                .unwrap_or_else(|error| {
                    panic!("seed scaling time-series rows {start}..{end}: {error}")
                });
        }
        context
            .cassie
            .midge
            .put_documents(
                COLLECTION,
                vec![(
                    Some("ts-retention-expired-sentinel".to_string()),
                    serde_json::json!({
                        "tenant": "tenant-retention",
                        "event_at": "2026-01-01T00:00:00Z",
                        "amount": 1,
                        "status": "expired-sentinel",
                    }),
                )],
            )
            .expect("seed expired retention sentinel");
    }
    let mut time_series = context.clone();
    time_series.collection = COLLECTION.to_string();
    time_series
}

pub fn projection_refresh_existing(
    context: &BenchContext,
    query_memory_budget_bytes: usize,
) -> Ready<usize> {
    let before = context.cassie.metrics();
    let result = context
        .cassie
        .execute_sql(
            &context.session,
            "REFRESH MATERIALIZED PROJECTION bench_projection",
            vec![],
        )
        .expect("refresh existing scaling projection");
    let after = context.cassie.metrics();
    assert!(
        metric_delta(&before, &after, "projections", "materialized_refreshes") > 0,
        "scaling projection refresh must record a refresh"
    );
    assert_scaling_resource_bounds_with_memory_limit(context, query_memory_budget_bytes);
    assert!(
        !result.command().is_empty(),
        "projection refresh command report"
    );
    ready(std::hint::black_box(usize::from(
        !result.command().is_empty(),
    )))
}

pub fn projection_verify_existing(context: &BenchContext) -> Ready<usize> {
    let before = context.cassie.metrics();
    let result = context
        .cassie
        .execute_sql(
            &context.session,
            "VERIFY PROJECTION bench_projection MODE full",
            vec![],
        )
        .expect("verify existing scaling projection");
    let after = context.cassie.metrics();
    assert!(
        metric_delta(&before, &after, "projections", "integrity_verifications") > 0,
        "scaling projection verification must record a verification"
    );
    assert_scaling_resource_bounds(context);
    assert_eq!(result.rows().len(), 1, "projection verification report");
    ready(std::hint::black_box(result.rows().len()))
}

fn assert_fixture_boundaries(context: &BenchContext, expected_rows: usize) {
    assert!(expected_rows > 0, "scaling fixture must not be empty");
    for id in ["doc-0".to_string(), format!("doc-{}", expected_rows - 1)] {
        assert!(
            context
                .cassie
                .midge
                .get_document("bench_documents", &id)
                .expect("read scaling fixture boundary")
                .is_some(),
            "scaling fixture must contain boundary document '{id}'"
        );
    }
}

fn metric_delta(
    before: &serde_json::Value,
    after: &serde_json::Value,
    family: &str,
    metric: &str,
) -> u64 {
    after[family][metric]
        .as_u64()
        .unwrap_or_default()
        .saturating_sub(before[family][metric].as_u64().unwrap_or_default())
}
