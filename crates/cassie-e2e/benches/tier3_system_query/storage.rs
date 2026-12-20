//! Storage qualification through a secondary column batch index.

use std::{cell::Cell, time::Instant};

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    BenchmarkObservation, CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_runtime::{controls::QueryCancellationHandle, QueryResult};
use serde_json::json;

use super::workloads::{bench_document_write_batch_ranges, BENCH_DOCUMENT_WRITE_BATCH_ROWS};
use super::FIXTURE_ROWS;

#[path = "storage/oracles.rs"]
mod oracles;

const TABLE: &str = "bench_storage_codec";
const INDEX: &str = "bench_storage_codec_column";
const CREATE: &str = "CREATE INDEX bench_storage_codec_column ON bench_storage_codec USING column (slot, score) WITH (segment_size = 1000)";
const DROP: &str = "DROP INDEX bench_storage_codec_column ON bench_storage_codec";
const PROJECTION: &str = "SELECT score FROM bench_storage_codec WHERE slot >= 996";
const SEGMENT_ROWS: usize = 1_000;
const SLOT_THRESHOLD: usize = 996;
const MATCHES: usize = (FIXTURE_ROWS / SEGMENT_ROWS) * (SEGMENT_ROWS - SLOT_THRESHOLD);
const SEGMENTS: usize = FIXTURE_ROWS / SEGMENT_ROWS;
const QUERY_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const STORAGE_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const MEMTABLE_BYTES: usize = 512 * 1024 * 1024;

pub(super) fn run(runner: &mut CassieStressRunner) {
    let projection = case("storage_alp_projection", "100k-indexed");
    let build = case("storage_alp_index_build", "100k-index-build");
    let measure_projection = runner.is_enabled(&projection);
    let measure_build = runner.is_enabled(&build);
    if !measure_projection && !measure_build {
        return;
    }

    let started = Instant::now();
    let (index_bytes, written_bytes) = preflight();
    let preflight_time = started.elapsed();
    if measure_projection {
        let started = Instant::now();
        let fixture = Fixture::open();
        let generation = fixture.generation();
        assert_create(&fixture.query(CREATE));
        let setup_ns = (preflight_time + started.elapsed()).as_nanos().max(1);
        measure_read(runner, projection, &fixture, setup_ns, index_bytes);
        assert_eq!(fixture.generation(), generation);
        assert_eq!(
            oracles::should_publish_exact_alp_chunks(&fixture),
            index_bytes
        );
        fixture.finish();
    }
    if measure_build {
        let started = Instant::now();
        let fixture = Fixture::open();
        let generation = fixture.generation();
        let setup_ns = (preflight_time + started.elapsed()).as_nanos().max(1);
        measure_index_build(runner, build, &fixture, setup_ns, written_bytes);
        assert_eq!(
            oracles::should_publish_exact_alp_chunks(&fixture),
            index_bytes
        );
        oracles::should_project_nullable_scores_from_the_published_index(&fixture);
        assert_eq!(fixture.generation(), generation);
        fixture.finish();
    }
}

fn preflight() -> (usize, u64) {
    let fixture = Fixture::open();
    let before = BuildWork::read(&fixture);
    assert_create(&fixture.query(CREATE));
    let index_bytes = oracles::should_publish_exact_alp_chunks(&fixture);
    let written_bytes = assert_build_work(&before, &BuildWork::read(&fixture), 1);
    oracles::should_project_nullable_scores_from_the_published_index(&fixture);
    fixture.finish();
    (index_bytes, written_bytes)
}

fn case(workload: &str, scale: &str) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Representative,
            FIXTURE_ROWS,
            "tier3_system_query/100k-storage-alp",
        ),
        OperationUnit::Statement,
    )
}

fn base_metadata(case: StressCase, fixture: &Fixture, setup_ns: u128) -> StressCase {
    let cassie = fixture.cassie.clone();
    case.metadata("setup_time_ns", setup_ns.to_string())
        .parameter("fixture_storage_mode", "memory")
        .parameter(
            "fixture_write_batch_rows",
            BENCH_DOCUMENT_WRITE_BATCH_ROWS.to_string(),
        )
        .parameter("query_budget_bytes", QUERY_BUDGET_BYTES.to_string())
        .parameter(
            "storage_memory_budget_bytes",
            STORAGE_BUDGET_BYTES.to_string(),
        )
        .parameter("storage_memtable_size_bytes", MEMTABLE_BYTES.to_string())
        .parameter("segment_rows", SEGMENT_ROWS.to_string())
        .parameter("plan_cache_policy", "invalidate_l1_in_setup_cf2_disabled")
        .parameter("row_and_lane_cache_budget_bytes", "0")
        .metadata("alp_chunks_per_index", SEGMENTS.to_string())
        .runtime_evidence(move || cassie.metrics())
}

fn measure_read(
    runner: &mut CassieStressRunner,
    case: StressCase,
    fixture: &Fixture,
    setup_ns: u128,
    index_bytes: usize,
) {
    let before = fixture.cassie.runtime().snapshot();
    let calls = Cell::new(0);
    let case = base_metadata(case, fixture, setup_ns)
        .metadata("result_cardinality", MATCHES.to_string())
        .metadata("column_scan_segments_per_statement", SEGMENTS.to_string())
        .metadata(
            "column_scan_chunks_per_statement",
            (SEGMENTS * 3).to_string(),
        )
        .metadata(
            "column_scan_predicates_per_statement",
            FIXTURE_ROWS.to_string(),
        )
        .metadata(
            "column_scan_materialized_values_per_statement",
            (MATCHES * 2).to_string(),
        )
        .metadata("alp_score_encoded_bytes", index_bytes.to_string())
        .preflight_evidence("column_batch_alp_projection", "none");
    runner.measure_batch_with_setup(
        case,
        1,
        || fixture.prepare(&calls),
        |cancellation| fixture.observe(PROJECTION, &cancellation, oracles::assert_projection_shape),
    );
    oracles::assert_projection_work(&before, &fixture.cassie.runtime().snapshot(), calls.get());
}

fn measure_index_build(
    runner: &mut CassieStressRunner,
    case: StressCase,
    fixture: &Fixture,
    setup_ns: u128,
    written_bytes: u64,
) {
    let before = BuildWork::read(fixture);
    let calls = Cell::new(0);
    let case = base_metadata(case, fixture, setup_ns)
        .metadata("result_cardinality", "0")
        .metadata("column_index_rebuilds_per_statement", "1")
        .metadata(
            "column_index_source_rows_per_statement",
            FIXTURE_ROWS.to_string(),
        )
        .metadata(
            "column_index_encoded_bytes_per_statement",
            written_bytes.to_string(),
        )
        .preflight_evidence("column_batch_alp_index_build", "none");
    runner.measure_batch_with_setup(
        case,
        1,
        || {
            if calls.get() > 0 {
                assert_eq!(fixture.query(DROP).command(), "DROP INDEX");
            }
            fixture.prepare(&calls)
        },
        |cancellation| fixture.observe(CREATE, &cancellation, assert_create),
    );
    let after = BuildWork::read(fixture);
    assert_eq!(
        assert_build_work(&before, &after, calls.get()),
        written_bytes
    );
}

fn assert_create(result: &QueryResult) {
    assert_eq!(result.command(), "CREATE INDEX");
    assert_eq!(result.row_count(), 0);
}

fn row_id(index: usize) -> String {
    format!("storage-alp-{index:06}")
}

struct Fixture {
    session: CassieSession,
    cassie: Cassie,
}

impl Fixture {
    fn open() -> Self {
        let mut config = CassieRuntimeConfig::default();
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        config.limits.cf2_plan_ttl_seconds = 0;
        config.limits.operator_feedback_enabled = false;
        config.limits.adaptive_execution_enabled = false;
        config.limits.lane_cache_max_bytes = 0;
        config.limits.row_cache_max_bytes = 0;
        config.limits.query_memory_budget_bytes = QUERY_BUDGET_BYTES;
        config.storage_memory_budget_bytes = Some(STORAGE_BUDGET_BYTES);
        config.storage_memtable_size_bytes = Some(MEMTABLE_BYTES);
        let cassie = Cassie::new_in_memory_with_config(config).expect("open storage codec fixture");
        let storage = cassie.midge.native_memory_configuration();
        assert_eq!(storage.mode, "memory");
        assert_eq!(storage.total, STORAGE_BUDGET_BYTES);
        assert_eq!(storage.memtable_limit, MEMTABLE_BYTES);
        cassie.startup().expect("start storage codec fixture");
        let session = cassie.create_session("root", None);
        let fixture = Self { session, cassie };
        fixture.seed();
        fixture
    }

    fn seed(&self) {
        self.query(
            "CREATE TABLE bench_storage_codec (slot BIGINT NOT NULL, score DOUBLE PRECISION)",
        );
        for range in bench_document_write_batch_ranges(FIXTURE_ROWS) {
            let count = range.len();
            let documents = range
                .map(|index| {
                    let order = i32::try_from(index).expect("source ordinal fits i32");
                    let score =
                        (!index.is_multiple_of(17)).then(|| f64::from(order - 50_000) / 4.0);
                    (
                        Some(row_id(index)),
                        json!({"slot": index % SEGMENT_ROWS, "score": score}),
                    )
                })
                .collect();
            let written = self
                .cassie
                .midge
                .put_fresh_documents(TABLE, documents)
                .expect("publish storage codec fixture rows");
            assert_eq!(written.len(), count);
        }
    }

    fn generation(&self) -> u64 {
        self.cassie
            .midge
            .collection_generation(TABLE)
            .expect("read source generation")
    }

    fn query(&self, sql: &str) -> QueryResult {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .unwrap_or_else(|error| panic!("embedded storage SQL {sql}: {error}"))
    }

    fn prepare(&self, calls: &Cell<u64>) -> QueryCancellationHandle {
        self.cassie.runtime().invalidate_plan_cache();
        calls.set(calls.get() + 1);
        QueryCancellationHandle::new()
    }

    fn observe(
        &self,
        sql: &str,
        cancellation: &QueryCancellationHandle,
        assert_result: fn(&QueryResult),
    ) -> Observation {
        self.cassie
            .execute_sql_with_cancellation_converted(
                &self.session,
                sql,
                vec![],
                cancellation,
                |result, controls| {
                    assert_result(&result);
                    let peak = controls.peak_query_memory_bytes();
                    assert!(
                        peak <= QUERY_BUDGET_BYTES,
                        "SQL used {peak} accounted bytes"
                    );
                    Ok(Observation {
                        cardinality: u64::try_from(result.row_count()).expect("row count fits u64"),
                        peak: u64::try_from(peak).expect("request peak fits u64"),
                    })
                },
            )
            .unwrap_or_else(|error| panic!("timed embedded storage SQL {sql}: {error}"))
    }

    fn finish(self) {
        let snapshot = self.cassie.runtime().snapshot();
        assert_eq!(snapshot.execution_result_cache.hits, 0);
        assert_eq!(snapshot.query.current_accounted_memory_bytes, 0);
        assert_eq!(snapshot.runtime.running_queries, 0);
        assert_eq!(snapshot.runtime.active_operator_workers, 0);
        assert_eq!(self.session.transaction_status(), "idle");
        drop(self.session);
        self.cassie.shutdown();
    }
}

struct BuildWork {
    builds: u64,
    source: u64,
    chunks: u64,
    bytes: u64,
}

impl BuildWork {
    fn read(fixture: &Fixture) -> Self {
        let metrics = fixture.cassie.midge.column_batch_operational_metrics();
        Self {
            builds: metrics["full_rebuilds"]
                .as_u64()
                .expect("full rebuild counter"),
            source: metrics["maintenance_source_rows"]
                .as_u64()
                .expect("source row counter"),
            chunks: metrics["codec_choices"]["alp"].as_u64().unwrap_or(0),
            bytes: metrics["maintenance_bytes"]
                .as_u64()
                .expect("encoded byte counter"),
        }
    }
}

fn assert_build_work(before: &BuildWork, after: &BuildWork, calls: u64) -> u64 {
    let source = u64::try_from(FIXTURE_ROWS).expect("source count fits u64");
    let chunks = u64::try_from(SEGMENTS).expect("segment count fits u64");
    assert_ne!(calls, 0);
    assert_eq!(after.builds - before.builds, calls);
    assert_eq!(after.source - before.source, calls * source);
    assert_eq!(after.chunks - before.chunks, calls * chunks);
    let bytes = after.bytes - before.bytes;
    assert!(bytes > 0);
    assert_eq!(bytes % calls, 0);
    bytes / calls
}

struct Observation {
    cardinality: u64,
    peak: u64,
}

impl BenchmarkObservation for Observation {
    fn cardinality(&self) -> u64 {
        self.cardinality
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        Some(self.peak)
    }
}
