use std::cell::RefCell;
use std::cmp::Ordering;
use std::time::{Duration, Instant};

use cassie::types::{Value, Vector};

use ann_recall::RecallScore;

const BENCHMARK: &str = "tier3_system_query";
const FIXTURE_SCALE: &str = "100k";
const FIXTURE_ROWS: usize = 100_000;
const FIXTURE_ROWS_U64: u64 = 100_000;
const RELATIONAL_SQL: &str = "SELECT id FROM bench_documents WHERE status = $1 AND score >= $2 ORDER BY status DESC, score ASC LIMIT 50";
const COLUMN_SQL: &str = "SELECT COUNT(*) AS rows, SUM(score) AS score_sum, AVG(score) AS score_avg, MIN(score) AS score_min, MAX(score) AS score_max FROM bench_documents WHERE status = 'approved' AND score >= 90";
const FULLTEXT_SQL: &str = "SELECT _id, search_score(body, $1) AS score FROM bench_documents WHERE search(body, $1) ORDER BY score DESC LIMIT 20";
const VECTOR_SQL: &str = "SELECT _id, vector_distance(embedding, $1) AS distance FROM bench_documents ORDER BY distance ASC LIMIT 20";
const HYBRID_SQL: &str = "SELECT _id, hybrid_score(search_score(body, $1), vector_score(embedding, $2)) AS score FROM bench_documents ORDER BY score DESC LIMIT 20";
const JOIN_SQL: &str = "SELECT bench_join_users.name, bench_join_orders.total FROM bench_join_users JOIN bench_join_orders ON bench_join_users.user_key = bench_join_orders.order_user_key LIMIT 50";
const TIME_SERIES_SQL: &str = "SELECT tenant, amount FROM bench_time_series_events WHERE tenant = $1 AND event_at >= $2 AND event_at < $3 ORDER BY event_at LIMIT 512";
const TIME_SERIES_EXPECTED_ROWS: usize = 512;
const COLUMN_SEGMENTS: u64 = 391;
const COLUMN_QUERIES_PER_BATCH: u64 = 32;
const TIME_SERIES_QUERIES_PER_BATCH: u64 = 2;
const VECTOR_DIMENSIONS: usize = 3;
const QUERY_VECTOR: [f32; VECTOR_DIMENSIONS] = [1.0, 0.0, 0.0];
const VECTOR_FIXTURE_SEED: u64 = 0;
const VECTOR_TOP_K: usize = 20;
const HNSW_M: usize = 32;
const HNSW_EF_CONSTRUCTION: usize = 256;
const HNSW_EF_SEARCH: usize = 256;
const IVFFLAT_LISTS: usize = 64;
const IVFFLAT_PROBES: usize = 16;
const IVFFLAT_TRAINING_SAMPLE_SIZE: usize = 4_096;
const IVFFLAT_TRAINING_SEED: u64 = 42;
const ANN_RECALL_FLOOR: f64 = 0.90;

#[path = "support/ann_recall.rs"]
mod ann_recall;
#[path = "tier3_system_query/binder.rs"]
mod binder;
#[path = "support/column_diagnostics.rs"]
mod column_diagnostics;
#[path = "tier3_system_query/ddl.rs"]
mod ddl;
#[path = "tier3_system_query/embeddings.rs"]
mod embeddings;
#[path = "tier3_system_query/executor.rs"]
mod executor;
#[path = "tier3_system_query/expressions.rs"]
mod expressions;
#[path = "support/fixture_dir.rs"]
mod fixture_dir;
#[path = "tier3_system_query/foreign_keys.rs"]
mod foreign_keys;
#[path = "tier3_system_query/maintenance.rs"]
mod maintenance;
#[path = "tier3_system_query/mutation_catalog.rs"]
mod mutation_catalog;
#[path = "tier3_system_query/mutations.rs"]
mod mutations;
#[path = "support/performance_benchmarks.rs"]
pub mod performance_benchmarks;
#[path = "tier3_system_query/planner.rs"]
mod planner;
#[path = "tier3_system_query/queries.rs"]
mod queries;
#[path = "tier3_system_query/search.rs"]
mod search;
#[path = "tier3_system_query/storage.rs"]
mod storage;
#[path = "support/stress.rs"]
pub mod stress;
#[path = "support/workloads.rs"]
mod workloads;

fn main() {
    if foreign_keys::profile() {
        return;
    }
    if mutation_catalog::profile() {
        return;
    }
    let mut runner = stress::runner(performance_benchmarks::BenchmarkTier::Tier3, BENCHMARK);
    ddl::run(&mut runner);
    embeddings::run(&mut runner);
    expressions::run(&mut runner);
    planner::run(&mut runner);
    search::run(&mut runner);
    binder::run(&mut runner);
    maintenance::run(&mut runner);
    foreign_keys::run(&mut runner);
    mutation_catalog::run(&mut runner);
    mutations::run(&mut runner);
    storage::run(&mut runner);
    executor::run(&mut runner);
    let core_cases = CoreCases::select(&runner);
    let join_case = selected_case(&runner, "vectorized_join_query");
    let time_series_cases = TimeSeriesCases::select(&runner);
    if !core_cases.any_enabled() && join_case.is_none() && !time_series_cases.any_enabled() {
        runner.finish();
        return;
    }

    workloads::configure_tier3_environment();
    let runtime = workloads::runtime();
    let fixture_setup_started = Instant::now();
    let context = runtime
        .block_on(workloads::tier3_query_context_with_indexes(
            "tier3-query-100k",
            FIXTURE_ROWS,
            core_cases.fixture_indexes(),
        ))
        .expect("Tier 3 shared query fixture");
    // Removes the fixture even when a later assertion panics.
    let _fixture_dir = fixture_dir::FixtureDir::new(context.data_dir.clone());
    workloads::assert_fixture_boundaries(&context, &context.collection, "doc-0", "doc-99999");
    if core_cases.column.is_some() {
        execute_ddl(
            &context,
            "CREATE INDEX bench_documents_column_idx ON bench_documents USING column (title, body, status, score) WITH (segment_size = 256)",
        );
    }
    workloads::prepare_tier3_query_domains(
        &context,
        FIXTURE_ROWS,
        workloads::Tier3QueryDomains {
            join: join_case.is_some(),
            time_series: false,
        },
    )
    .expect("prepare Tier 3 query domains in shared fixture");
    let fixture_setup = fixture_setup_started.elapsed();
    workloads::assert_result_cache_disabled(&context);

    bench_core_representatives(&mut runner, &context, fixture_setup, core_cases);
    bench_join_representative(&mut runner, &context, fixture_setup, join_case);
    bench_time_series_representatives(&mut runner, &runtime, time_series_cases);
    workloads::assert_result_cache_disabled(&context);

    let data_dir = context.data_dir.clone();
    context.cassie.shutdown();
    drop(context);
    runner.finish();
    if data_dir.is_dir() {
        std::fs::remove_dir_all(&data_dir).expect("clean up Tier 3 query fixture directory");
    } else if data_dir.exists() {
        std::fs::remove_file(&data_dir).expect("clean up Tier 3 query fixture marker");
    }
    assert!(!data_dir.exists(), "Tier 3 query fixture cleanup");
}

struct CoreCases {
    relational: Option<stress::StressCase>,
    column: Option<stress::StressCase>,
    fulltext: Option<stress::StressCase>,
    vector_exact: Option<stress::StressCase>,
    vector_hnsw: Option<stress::StressCase>,
    vector_ivf: Option<stress::StressCase>,
    hybrid: Option<stress::StressCase>,
}

impl CoreCases {
    fn select(runner: &stress::CassieStressRunner) -> Self {
        Self {
            relational: selected_case(runner, "mixed_order_scalar_query"),
            column: selected_case(runner, "column_batch_query"),
            fulltext: selected_case(runner, "full_text_query"),
            vector_exact: selected_case(runner, "vector_exact_query"),
            vector_hnsw: selected_case(runner, "vector_hnsw_persisted"),
            vector_ivf: selected_case(runner, "vector_ivfflat_persisted"),
            hybrid: selected_case(runner, "hybrid_query"),
        }
    }

    fn any_enabled(&self) -> bool {
        self.relational.is_some()
            || self.column.is_some()
            || self.fulltext.is_some()
            || self.vector_exact.is_some()
            || self.vector_hnsw.is_some()
            || self.vector_ivf.is_some()
            || self.hybrid.is_some()
    }

    fn fixture_indexes(&self) -> workloads::Tier3QueryIndexes {
        workloads::Tier3QueryIndexes {
            scalar: self.relational.is_some(),
            fulltext: self.fulltext.is_some() || self.hybrid.is_some(),
        }
    }
}

fn bench_core_representatives(
    runner: &mut stress::CassieStressRunner,
    context: &workloads::BenchContext,
    fixture_setup: Duration,
    cases: CoreCases,
) {
    if !cases.any_enabled() {
        return;
    }

    if let Some(case) = cases.relational {
        let case_setup = Instant::now();
        let preflight = workloads::assert_explain_contains(
            context,
            RELATIONAL_SQL,
            relational_params(),
            "bench_documents_status_score_idx",
        );
        let case = evidenced(
            case,
            context,
            fixture_setup + case_setup.elapsed(),
            preflight,
        );
        runner.measure_batch(case, 1, || {
            workloads::execute_expected_query(context, RELATIONAL_SQL, relational_params(), 50)
        });
    }

    bench_column_representative(runner, context, fixture_setup, cases.column);

    if let Some(case) = cases.fulltext {
        let case_setup = Instant::now();
        let preflight = workloads::assert_explain_contains(
            context,
            FULLTEXT_SQL,
            fulltext_params(),
            "collection=postgres.public.bench_documents",
        );
        let case = evidenced(
            case,
            context,
            fixture_setup + case_setup.elapsed(),
            preflight,
        );
        let before = context.cassie.metrics();
        runner.measure_batch(case, 1, || {
            workloads::execute_expected_query(context, FULLTEXT_SQL, fulltext_params(), 20)
        });
        let after = context.cassie.metrics();
        assert_metric_increased(&before, &after, "search", "posting_reads_total");
        assert_metric_unchanged(&before, &after, "search", "row_scan_fallback_total");
    }

    bench_vector_exact_representative(runner, context, fixture_setup, cases.vector_exact);

    bench_indexed_vector_representatives(
        runner,
        context,
        fixture_setup,
        cases.hybrid,
        cases.vector_hnsw,
        cases.vector_ivf,
    );
}

fn bench_column_representative(
    runner: &mut stress::CassieStressRunner,
    context: &workloads::BenchContext,
    fixture_setup: Duration,
    case: Option<stress::StressCase>,
) {
    let Some(case) = case else {
        return;
    };
    let case_setup = Instant::now();
    let preflight = workloads::assert_explain_contains(
        context,
        COLUMN_SQL,
        vec![],
        "aggregate_acceleration=true",
    );
    let case = evidenced(
        case.parameter("logical_unit", "query")
            .parameter("queries_per_logical_operation", "1"),
        context,
        fixture_setup + case_setup.elapsed(),
        preflight,
    );
    let before = context.cassie.metrics();
    queries::measure(runner, case, COLUMN_QUERIES_PER_BATCH, || {
        execute_column_evidence(context)
    });
    let after = context.cassie.metrics();
    assert_metric_increased(&before, &after, "aggregate_acceleration", "scans");
    assert_metric_increased(&before, &after, "column_batches", "selected_rows");
    let operations = metric_delta(&before, &after, "aggregate_acceleration", "scans");
    let segment_bound = operations.saturating_mul(COLUMN_SEGMENTS);
    assert_metric_delta_bounded(
        &before,
        &after,
        "aggregate_acceleration",
        "accelerated_segments",
        segment_bound,
    );
    assert_metric_unchanged(
        &before,
        &after,
        "aggregate_acceleration",
        "row_blob_fallbacks",
    );
    assert_metric_unchanged(&before, &after, "column_batches", "fallback_scans");
    assert_metric_unchanged(&before, &after, "column_batches", "row_blob_fetches");
    assert_storage_read_bound(&before, &after, segment_bound.saturating_mul(4));
    assert_query_cleanup(context);
}

fn bench_vector_exact_representative(
    runner: &mut stress::CassieStressRunner,
    context: &workloads::BenchContext,
    fixture_setup: Duration,
    case: Option<stress::StressCase>,
) {
    let Some(case) = case else {
        return;
    };
    let case_setup = Instant::now();
    let preflight = workloads::assert_vector_preflight(
        context,
        VECTOR_SQL,
        vector_params(),
        "collection=postgres.public.bench_documents",
        FIXTURE_ROWS,
        workloads::VectorAccessPath::Exact,
    );
    let case = evidenced(
        case.parameter("queries_per_logical_operation", "1"),
        context,
        fixture_setup + case_setup.elapsed(),
        preflight,
    );
    let before = context.cassie.metrics();
    let expected_rows = RefCell::new(None);
    queries::measure(runner, case, 1, || {
        execute_vector_evidence(context, &expected_rows)
    });
    let after = context.cassie.metrics();
    assert_metric_increased(&before, &after, "vector", "count");
    assert_metric_unchanged(&before, &after, "vector", "hnsw_executions");
    assert_metric_unchanged(&before, &after, "vector", "ivfflat_executions");
    assert_metric_unchanged(&before, &after, "vector", "ann_reads_total");
    let operations = metric_delta(&before, &after, "vector", "count");
    let candidate_bound = operations.saturating_mul(FIXTURE_ROWS_U64);
    assert_metric_delta_bounded(
        &before,
        &after,
        "vector",
        "candidate_count_total",
        candidate_bound,
    );
    assert_storage_read_bound(&before, &after, candidate_bound.saturating_add(operations));
    assert_query_cleanup(context);
}

fn bench_indexed_vector_representatives(
    runner: &mut stress::CassieStressRunner,
    context: &workloads::BenchContext,
    fixture_setup: Duration,
    hybrid: Option<stress::StressCase>,
    hnsw: Option<stress::StressCase>,
    ivf: Option<stress::StressCase>,
) {
    let mut vector_index = None;
    let ann_exact_ids =
        (hnsw.is_some() || ivf.is_some()).then(|| workloads::vector_top_k_ids(context));
    if let Some(case) = hybrid {
        let case_setup = Instant::now();
        install_vector_index(context, &mut vector_index, VectorIndexKind::Hnsw);
        let preflight = workloads::assert_explain_contains(
            context,
            HYBRID_SQL,
            hybrid_params(),
            "mixed_execution=true",
        );
        let case = evidenced(
            case,
            context,
            fixture_setup + case_setup.elapsed(),
            preflight,
        );
        let before = context.cassie.metrics();
        runner.measure_batch(case, 1, || {
            workloads::execute_expected_query(context, HYBRID_SQL, hybrid_params(), 20)
        });
        let after = context.cassie.metrics();
        assert_metric_increased(&before, &after, "hybrid", "posting_reads_total");
        assert_metric_unchanged(&before, &after, "hybrid", "ann_reads_total");
        assert_metric_increased(&before, &after, "hybrid", "exact_reranks_total");
        assert_metric_unchanged(&before, &after, "hybrid", "prefilter_fallback_count_total");
    }

    if let Some(case) = hnsw {
        let case_setup = Instant::now();
        if !matches!(vector_index, Some(VectorIndexKind::Hnsw)) {
            install_vector_index(context, &mut vector_index, VectorIndexKind::Hnsw);
        }
        let recall = ann_recall_for_index(
            context,
            ann_exact_ids
                .as_ref()
                .expect("Tier 3 HNSW exact recall baseline"),
            "HNSW",
        );
        bench_ann_case(
            runner,
            hnsw_release_evidenced(case, recall),
            context,
            fixture_setup + case_setup.elapsed(),
            workloads::VectorAccessPath::Hnsw,
            "hnsw_executions",
            "hnsw_fallbacks",
        );
    }
    if let Some(case) = ivf {
        let case_setup = Instant::now();
        install_vector_index(context, &mut vector_index, VectorIndexKind::IvfFlat);
        let recall = ann_recall_for_index(
            context,
            ann_exact_ids
                .as_ref()
                .expect("Tier 3 IVFFlat exact recall baseline"),
            "IVFFlat",
        );
        bench_ann_case(
            runner,
            ivfflat_release_evidenced(case, recall),
            context,
            fixture_setup + case_setup.elapsed(),
            workloads::VectorAccessPath::IvfFlat,
            "ivfflat_executions",
            "ivfflat_fallbacks",
        );
    }
}

fn ann_recall_for_index(
    context: &workloads::BenchContext,
    exact_ids: &[String],
    index: &str,
) -> RecallScore {
    let indexed_ids = workloads::vector_top_k_ids(context);
    let recall = ann_recall::from_stored_rows(
        context,
        exact_ids,
        &indexed_ids,
        &QUERY_VECTOR,
        VECTOR_TOP_K,
    )
    .unwrap_or_else(|error| panic!("Tier 3 {index} recall@{VECTOR_TOP_K}: {error}"));
    assert!(
        recall.at_k >= ANN_RECALL_FLOOR,
        "Tier 3 {index} recall@{VECTOR_TOP_K} {} is below {ANN_RECALL_FLOOR} (strict ID overlap {})",
        recall.at_k,
        recall.strict_id_at_k,
    );
    recall
}

fn ivfflat_release_evidenced(case: stress::StressCase, recall: RecallScore) -> stress::StressCase {
    case.metadata("recall_at_k", format!("{:.6}", recall.at_k))
        .metadata(
            "strict_id_recall_at_k",
            format!("{:.6}", recall.strict_id_at_k),
        )
        .metadata("recall_floor", format!("{ANN_RECALL_FLOOR:.2}"))
        .metadata("exact_top_k", VECTOR_TOP_K.to_string())
        .metadata("vector_dimensions", VECTOR_DIMENSIONS.to_string())
        .metadata("distance_metric", "l2")
        .metadata("filter_selectivity", "unfiltered")
        .metadata("fixture_seed", VECTOR_FIXTURE_SEED.to_string())
        .metadata("ivfflat_lists", IVFFLAT_LISTS.to_string())
        .metadata("ivfflat_probes", IVFFLAT_PROBES.to_string())
        .metadata(
            "ivfflat_training_sample_size",
            IVFFLAT_TRAINING_SAMPLE_SIZE.to_string(),
        )
        .metadata("ivfflat_training_seed", IVFFLAT_TRAINING_SEED.to_string())
}

fn hnsw_release_evidenced(case: stress::StressCase, recall: RecallScore) -> stress::StressCase {
    case.metadata("recall_at_k", format!("{:.6}", recall.at_k))
        .metadata(
            "strict_id_recall_at_k",
            format!("{:.6}", recall.strict_id_at_k),
        )
        .metadata("recall_floor", format!("{ANN_RECALL_FLOOR:.2}"))
        .metadata("exact_top_k", VECTOR_TOP_K.to_string())
        .metadata("vector_dimensions", VECTOR_DIMENSIONS.to_string())
        .metadata("distance_metric", "l2")
        .metadata("fixture_seed", VECTOR_FIXTURE_SEED.to_string())
        .metadata("hnsw_m", HNSW_M.to_string())
        .metadata("hnsw_ef_construction", HNSW_EF_CONSTRUCTION.to_string())
        .metadata("hnsw_ef_search", HNSW_EF_SEARCH.to_string())
}

fn bench_ann_case(
    runner: &mut stress::CassieStressRunner,
    case: stress::StressCase,
    context: &workloads::BenchContext,
    setup_time: Duration,
    access_path: workloads::VectorAccessPath,
    execution_metric: &str,
    fallback_metric: &str,
) {
    let preflight_started = Instant::now();
    let preflight = workloads::assert_vector_preflight(
        context,
        VECTOR_SQL,
        vector_params(),
        "collection=postgres.public.bench_documents",
        FIXTURE_ROWS,
        access_path,
    );
    let case = evidenced(
        case,
        context,
        setup_time + preflight_started.elapsed(),
        preflight,
    );
    let before = context.cassie.metrics();
    let expected_rows = RefCell::new(None);
    queries::measure(runner, case, 1, || {
        execute_vector_evidence(context, &expected_rows)
    });
    let after = context.cassie.metrics();
    assert_metric_increased(&before, &after, "vector", execution_metric);
    assert_metric_unchanged(&before, &after, "vector", fallback_metric);
    let operations = metric_delta(&before, &after, "vector", execution_metric);
    let candidate_bound = operations.saturating_mul(FIXTURE_ROWS_U64);
    assert_metric_delta_bounded(
        &before,
        &after,
        "vector",
        "candidate_count_total",
        candidate_bound,
    );
    assert_metric_delta_bounded(
        &before,
        &after,
        "vector",
        "ann_reads_total",
        candidate_bound.saturating_mul(2),
    );
    assert_metric_delta_bounded(
        &before,
        &after,
        "vector",
        "candidate_row_fetches_total",
        candidate_bound,
    );
    assert_storage_read_bound(&before, &after, candidate_bound.saturating_mul(2));
    assert_query_cleanup(context);
}

fn bench_join_representative(
    runner: &mut stress::CassieStressRunner,
    context: &workloads::BenchContext,
    fixture_setup: Duration,
    case: Option<stress::StressCase>,
) {
    let Some(case) = case else {
        return;
    };
    let case_setup = Instant::now();
    queries::should_reject_incorrect_join_rows();
    workloads::assert_fixture_boundaries(context, "bench_join_users", "user-0", "user-99999");
    workloads::assert_fixture_boundaries(context, "bench_join_orders", "order-0", "order-99999");
    let preflight = workloads::assert_explain_contains(
        context,
        JOIN_SQL,
        vec![],
        "vectorized_join_candidate=true",
    );
    let case = evidenced(
        case,
        context,
        fixture_setup + case_setup.elapsed(),
        preflight,
    );
    let before = context.cassie.metrics();
    queries::measure(runner, case, 1, || {
        let result = context
            .cassie
            .execute_sql(&context.session, JOIN_SQL, vec![])
            .expect("Tier 3 vectorized join");
        assert!(
            queries::matches_join_fixture(result.rows()),
            "invalid Tier 3 join result"
        );
        std::hint::black_box(result.rows().len())
    });
    let after = context.cassie.metrics();
    assert_metric_increased(&before, &after, "joins", "vectorized_joins");
    assert_metric_unchanged(&before, &after, "joins", "vectorized_fallbacks");
}

fn bench_time_series_representatives(
    runner: &mut stress::CassieStressRunner,
    runtime: &tokio::runtime::Runtime,
    cases: TimeSeriesCases,
) {
    for (width, case) in cases.enabled() {
        let fixture_setup_started = Instant::now();
        let context = runtime
            .block_on(workloads::tier3_time_series_context(
                &format!("tier3-time-series-{}-100k", width.replace(' ', "-")),
                FIXTURE_ROWS,
                width,
            ))
            .expect("Tier 3 time-series fixture");
        // Removes the fixture even when a later assertion panics.
        let _fixture_dir = fixture_dir::FixtureDir::new(context.data_dir.clone());
        bench_time_series_width(
            runner,
            &context,
            fixture_setup_started.elapsed(),
            width,
            case,
        );
    }
}

fn bench_time_series_width(
    runner: &mut stress::CassieStressRunner,
    context: &workloads::BenchContext,
    fixture_setup: Duration,
    width: &'static str,
    case: stress::StressCase,
) {
    workloads::assert_fixture_boundaries(
        context,
        "bench_time_series_events",
        "ts-doc-0",
        "ts-doc-99999",
    );
    let preflight =
        workloads::assert_time_series_preflight(context, TIME_SERIES_SQL, time_series_params());
    let case = evidenced(
        case.parameter("queries_per_logical_operation", "1")
            .parameter("bucket_width", width),
        context,
        fixture_setup,
        preflight,
    );
    let before = context.cassie.metrics();
    runner.measure_batch(case, TIME_SERIES_QUERIES_PER_BATCH, || {
        execute_time_series_evidence(context)
    });
    let after = context.cassie.metrics();
    assert_metric_increased(&before, &after, "time_series", "bucket_native_hits");
    assert_metric_unchanged(&before, &after, "time_series", "fallback_scans");
}

struct TimeSeriesCases {
    minutes_15: Option<stress::StressCase>,
    hour_1: Option<stress::StressCase>,
    day_1: Option<stress::StressCase>,
}

impl TimeSeriesCases {
    fn select(runner: &stress::CassieStressRunner) -> Self {
        Self {
            minutes_15: selected_case(runner, "time_series_window_scan_15m"),
            hour_1: selected_case(runner, "time_series_window_scan_1h"),
            day_1: selected_case(runner, "time_series_window_scan_1d"),
        }
    }

    fn any_enabled(&self) -> bool {
        self.minutes_15.is_some() || self.hour_1.is_some() || self.day_1.is_some()
    }

    fn enabled(self) -> impl Iterator<Item = (&'static str, stress::StressCase)> {
        [
            ("15 minutes", self.minutes_15),
            ("1 hour", self.hour_1),
            ("1 day", self.day_1),
        ]
        .into_iter()
        .filter_map(|(width, case)| case.map(|case| (width, case)))
    }
}

fn selected_case(
    runner: &stress::CassieStressRunner,
    workload: &'static str,
) -> Option<stress::StressCase> {
    let case = stress::StressCase::new(workload, FIXTURE_SCALE)
        .runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Representative,
                FIXTURE_ROWS,
                "tier3_system_query/100k",
            ),
            stress::OperationUnit::Query,
        )
        .metadata(
            "query_memory_budget_bytes",
            workloads::ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES.to_string(),
        );
    runner.is_enabled(&case).then_some(case)
}

fn evidenced(
    case: stress::StressCase,
    context: &workloads::BenchContext,
    setup_time: Duration,
    preflight: workloads::QueryPreflightEvidence,
) -> stress::StressCase {
    case.metadata("setup_time_ns", setup_time.as_nanos().to_string())
        .preflight_evidence(preflight.selected_access_path, preflight.fallback_reason)
        .runtime_evidence({
            let evidence_cassie = context.cassie.clone();
            move || evidence_cassie.metrics()
        })
}

fn execute_ddl(context: &workloads::BenchContext, sql: &str) {
    context
        .cassie
        .execute_sql(&context.session, sql, vec![])
        .expect("Tier 3 fixture DDL");
}

fn execute_column_evidence(context: &workloads::BenchContext) -> usize {
    let result = context
        .cassie
        .execute_sql(&context.session, COLUMN_SQL, vec![])
        .expect("Tier 3 column representative query");
    let query_rows = result.rows();
    assert_eq!(query_rows.len(), 1, "Tier 3 column aggregate result");
    let aggregate = column_diagnostics::column_aggregate_result_or_panic(&query_rows[0]);
    assert_eq!(
        *aggregate.row_count, 5_000,
        "Tier 3 column aggregate row count"
    );
    assert_eq!(*aggregate.score_sum, 470_000, "Tier 3 column aggregate sum");
    assert_eq!(
        aggregate.score_average, "94.0000000000000000",
        "AVG(integer) should preserve its numeric result"
    );
    assert_eq!(*aggregate.min_score, 90, "Tier 3 column aggregate minimum");
    assert_eq!(*aggregate.max_score, 98, "Tier 3 column aggregate maximum");
    std::hint::black_box(query_rows.len())
}

fn execute_time_series_evidence(context: &workloads::BenchContext) -> usize {
    for _ in 0..TIME_SERIES_QUERIES_PER_BATCH {
        let result_rows = workloads::execute_expected_query(
            context,
            TIME_SERIES_SQL,
            time_series_params(),
            TIME_SERIES_EXPECTED_ROWS,
        );
        assert_eq!(
            result_rows, TIME_SERIES_EXPECTED_ROWS,
            "Tier 3 time-series result cardinality"
        );
    }
    std::hint::black_box(TIME_SERIES_EXPECTED_ROWS)
}

fn execute_vector_evidence(
    context: &workloads::BenchContext,
    expected_rows: &RefCell<Option<Vec<Vec<Value>>>>,
) -> usize {
    let result = context
        .cassie
        .execute_sql(&context.session, VECTOR_SQL, vector_params())
        .expect("Tier 3 vector representative query");
    assert_eq!(result.rows().len(), 20, "Tier 3 vector result cardinality");
    assert_vector_ordering(result.rows());
    let mut expected = expected_rows.borrow_mut();
    if let Some(expected) = expected.as_ref() {
        assert_eq!(
            result.rows(),
            *expected,
            "Tier 3 vector result must remain deterministic"
        );
    } else {
        *expected = Some(result.rows().to_vec());
    }
    std::hint::black_box(result.rows().len())
}

fn assert_vector_ordering(rows: &[Vec<Value>]) {
    let ids = rows
        .iter()
        .map(|row| {
            row.first()
                .and_then(Value::as_str)
                .expect("Tier 3 vector id")
        })
        .collect::<Vec<_>>();
    let mut unique_ids = ids.clone();
    unique_ids.sort_unstable();
    unique_ids.dedup();
    assert_eq!(unique_ids.len(), ids.len(), "Tier 3 vector ids are unique");

    for pair in rows.windows(2) {
        let left_id = pair[0][0].as_str().expect("left Tier 3 vector id");
        let right_id = pair[1][0].as_str().expect("right Tier 3 vector id");
        let left_distance = pair[0][1].as_f64().expect("left Tier 3 vector distance");
        let right_distance = pair[1][1].as_f64().expect("right Tier 3 vector distance");
        assert!(
            left_distance.is_finite() && left_distance >= 0.0,
            "left Tier 3 vector distance"
        );
        assert!(
            right_distance.is_finite() && right_distance >= 0.0,
            "right Tier 3 vector distance"
        );
        let ordering = left_distance
            .total_cmp(&right_distance)
            .then_with(|| left_id.cmp(right_id));
        assert_ne!(ordering, Ordering::Greater, "Tier 3 vector ordering");
    }
}

#[derive(Clone, Copy)]
enum VectorIndexKind {
    Hnsw,
    IvfFlat,
}

impl VectorIndexKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Hnsw => "bench_documents_embedding_hnsw_idx",
            Self::IvfFlat => "bench_documents_embedding_ivf_idx",
        }
    }

    const fn create_sql(self) -> &'static str {
        match self {
            Self::Hnsw => "CREATE INDEX bench_documents_embedding_hnsw_idx ON bench_documents USING vector (embedding) WITH (source_field = body, metric = l2, index_type = hnsw, m = 32, ef_construction = 256, ef_search = 256)",
            Self::IvfFlat => "CREATE INDEX bench_documents_embedding_ivf_idx ON bench_documents USING vector (embedding) WITH (source_field = body, metric = l2, index_type = ivfflat, lists = 64, probes = 16, training_sample_size = 4096, training_seed = 42)",
        }
    }
}

fn install_vector_index(
    context: &workloads::BenchContext,
    current: &mut Option<VectorIndexKind>,
    next: VectorIndexKind,
) {
    if let Some(index) = current.take() {
        let drop_sql = match index {
            VectorIndexKind::Hnsw => {
                "DROP INDEX bench_documents_embedding_hnsw_idx ON bench_documents"
            }
            VectorIndexKind::IvfFlat => {
                "DROP INDEX bench_documents_embedding_ivf_idx ON bench_documents"
            }
        };
        execute_ddl(context, drop_sql);
    }
    execute_ddl(context, next.create_sql());
    assert!(
        context
            .cassie
            .catalog
            .get_index("bench_documents", next.name())
            .is_some(),
        "Tier 3 vector index must be registered before measurement"
    );
    *current = Some(next);
}

fn relational_params() -> Vec<Value> {
    vec![Value::String("approved".to_string()), Value::Int64(10)]
}

fn fulltext_params() -> Vec<Value> {
    vec![Value::String("alpha".to_string())]
}

fn vector_params() -> Vec<Value> {
    vec![Value::Vector(Vector::new(QUERY_VECTOR.to_vec()))]
}

fn hybrid_params() -> Vec<Value> {
    vec![
        Value::String("alpha delta".to_string()),
        Value::Vector(Vector::new(vec![1.0, 0.0, 0.0])),
    ]
}

fn time_series_params() -> Vec<Value> {
    vec![
        Value::String("tenant-a".to_string()),
        Value::String("2026-01-10T00:00:00Z".to_string()),
        Value::String("2026-01-12T00:00:00Z".to_string()),
    ]
}

fn metric(snapshot: &serde_json::Value, section: &str, key: &str) -> u64 {
    snapshot[section][key].as_u64().unwrap_or_default()
}

fn metric_delta(
    before: &serde_json::Value,
    after: &serde_json::Value,
    section: &str,
    key: &str,
) -> u64 {
    metric(after, section, key).saturating_sub(metric(before, section, key))
}

fn assert_metric_increased(
    before: &serde_json::Value,
    after: &serde_json::Value,
    section: &str,
    key: &str,
) {
    assert!(
        metric(after, section, key) > metric(before, section, key),
        "Tier 3 metric {section}.{key} did not increase"
    );
}

fn assert_metric_unchanged(
    before: &serde_json::Value,
    after: &serde_json::Value,
    section: &str,
    key: &str,
) {
    assert_eq!(
        metric(after, section, key),
        metric(before, section, key),
        "Tier 3 metric {section}.{key} reported a fallback"
    );
}

fn assert_metric_delta_bounded(
    before: &serde_json::Value,
    after: &serde_json::Value,
    section: &str,
    key: &str,
    maximum: u64,
) {
    let observed = metric_delta(before, after, section, key);
    assert!(
        observed > 0,
        "Tier 3 metric {section}.{key} did not publish final-path evidence"
    );
    assert!(
        observed <= maximum,
        "Tier 3 metric {section}.{key} exceeded its bound: {observed} > {maximum}"
    );
}

fn assert_storage_read_bound(before: &serde_json::Value, after: &serde_json::Value, maximum: u64) {
    let reads = storage_reads(after).saturating_sub(storage_reads(before));
    assert!(
        reads <= maximum,
        "Tier 3 storage reads exceeded their bound: {reads} > {maximum}"
    );
}

fn storage_reads(snapshot: &serde_json::Value) -> u64 {
    ["schema", "data", "temp", "default"]
        .into_iter()
        .map(|family| {
            snapshot["storage"][family]["reads"]
                .as_u64()
                .unwrap_or_default()
        })
        .sum()
}

fn assert_query_cleanup(context: &workloads::BenchContext) {
    assert_query_cleanup_with_budget(context, workloads::ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES);
}

fn assert_query_cleanup_with_budget(context: &workloads::BenchContext, budget: usize) {
    let metrics = context.cassie.metrics();
    assert_eq!(
        metric(&metrics, "runtime", "running_queries"),
        0,
        "Tier 3 query cleanup"
    );
    assert_eq!(
        metric(&metrics, "runtime", "active_operator_workers"),
        0,
        "Tier 3 worker cleanup"
    );
    assert_eq!(
        metric(&metrics, "query", "current_accounted_memory_bytes"),
        0,
        "Tier 3 memory cleanup"
    );
    assert!(
        metric(&metrics, "query", "peak_accounted_memory_bytes")
            <= u64::try_from(budget).expect("Tier 3 memory budget should fit u64"),
        "Tier 3 peak query memory bound"
    );
}
