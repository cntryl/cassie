//! A merge join with a large duplicate run and many lower unmatched keys.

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

#[path = "executor/oracles.rs"]
mod oracles;

const PROBE: &str = "bench_exec_probe";
const SKEW: &str = "bench_exec_skew";
const SQL: &str = "SELECT bench_exec_probe.k, bench_exec_skew.tag
    FROM bench_exec_probe JOIN bench_exec_skew ON bench_exec_probe.k = bench_exec_skew.k
    ORDER BY bench_exec_probe.k, bench_exec_skew.tag";
const PIVOT: usize = 8_192;
const RUN_ROWS: usize = 512;
const QUERY_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const STORAGE_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const MEMTABLE_BYTES: usize = 512 * 1024 * 1024;

pub(super) fn run(runner: &mut CassieStressRunner) {
    let case = StressCase::new("executor_skewed_merge", "100k-skewed-merge").runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Representative,
            FIXTURE_ROWS,
            "tier3_system_query/100k-skewed-merge",
        ),
        OperationUnit::Statement,
    );
    if !runner.is_enabled(&case) {
        return;
    }

    let setup_started = Instant::now();
    let preflight = Fixture::open();
    oracles::should_match_each_duplicate_to_the_one_equal_probe(&preflight);
    preflight.finish();

    let fixture = Fixture::open();
    let setup_ns = setup_started.elapsed().as_nanos().max(1);
    measure(runner, case, &fixture, setup_ns);
    fixture.finish();
}

fn measure(runner: &mut CassieStressRunner, case: StressCase, fixture: &Fixture, setup_ns: u128) {
    let cassie = fixture.cassie.clone();
    let before = fixture.cassie.runtime().snapshot();
    let calls = Cell::new(0_u64);
    let case = case
        .metadata("setup_time_ns", setup_ns.to_string())
        .metadata("result_cardinality", RUN_ROWS.to_string())
        .metadata("merge_probe_rows_per_statement", FIXTURE_ROWS.to_string())
        .metadata("merge_duplicate_rows_per_statement", RUN_ROWS.to_string())
        .metadata("merge_lower_keys_per_statement", PIVOT.to_string())
        .metadata("merge_matches_per_statement", RUN_ROWS.to_string())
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
        .parameter("plan_cache_policy", "invalidate_l1_in_setup_cf2_disabled")
        .parameter("vectorized_joins_enabled", "false")
        .metadata("preflight_runtime_join_strategy", "merge")
        .preflight_evidence("runtime_join", "runtime-join-required")
        .runtime_evidence(move || cassie.metrics());
    runner.measure_batch_with_setup(
        case,
        1,
        || {
            fixture.cassie.runtime().invalidate_plan_cache();
            calls.set(calls.get() + 1);
            QueryCancellationHandle::new()
        },
        |cancellation| fixture.observe(&cancellation),
    );
    oracles::assert_work(&before, &fixture.cassie.runtime().snapshot(), calls.get());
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
        config.limits.vectorized_joins_enabled = false;
        config.limits.parallel_scan_workers = 1;
        config.limits.row_cache_max_bytes = 0;
        config.limits.lane_cache_max_bytes = 0;
        config.limits.query_memory_budget_bytes = QUERY_BUDGET_BYTES;
        config.storage_memory_budget_bytes = Some(STORAGE_BUDGET_BYTES);
        config.storage_memtable_size_bytes = Some(MEMTABLE_BYTES);
        let cassie = Cassie::new_in_memory_with_config(config).expect("open merge fixture");
        let storage = cassie.midge.native_memory_configuration();
        assert_eq!(storage.mode, "memory");
        assert_eq!(storage.total, STORAGE_BUDGET_BYTES);
        assert_eq!(storage.memtable_limit, MEMTABLE_BYTES);
        cassie.startup().expect("start merge fixture");
        let session = cassie.create_session("root", None);
        let fixture = Self { session, cassie };
        fixture.seed();
        fixture
    }

    fn seed(&self) {
        self.query("CREATE TABLE bench_exec_probe (k BIGINT NOT NULL)");
        self.query("CREATE TABLE bench_exec_skew (k BIGINT NOT NULL, tag BIGINT NOT NULL)");
        for (table, rows) in [(PROBE, FIXTURE_ROWS), (SKEW, RUN_ROWS)] {
            for range in bench_document_write_batch_ranges(rows) {
                let count = range.len();
                let documents = range
                    .map(|index| {
                        let payload = if table == PROBE {
                            json!({"k": index})
                        } else {
                            json!({"k": PIVOT, "tag": index})
                        };
                        (Some(format!("executor-{index:06}")), payload)
                    })
                    .collect();
                let written = self
                    .cassie
                    .midge
                    .put_fresh_documents(table, documents)
                    .expect("write merge fixture batch");
                assert_eq!(written.len(), count);
            }
        }
    }

    fn query(&self, sql: &str) -> QueryResult {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .unwrap_or_else(|error| panic!("embedded merge SQL {sql}: {error}"))
    }

    fn observe(&self, cancellation: &QueryCancellationHandle) -> Observation {
        self.cassie
            .execute_sql_with_cancellation_converted(
                &self.session,
                SQL,
                vec![],
                cancellation,
                |result, controls| {
                    oracles::assert_shape(&result);
                    let peak = controls.peak_query_memory_bytes();
                    assert!((1..=QUERY_BUDGET_BYTES).contains(&peak));
                    Ok(Observation {
                        rows: u64::try_from(result.row_count()).expect("result count fits u64"),
                        peak: u64::try_from(peak).expect("request peak fits u64"),
                    })
                },
            )
            .expect("timed merge join")
    }

    fn finish(self) {
        assert_eq!(self.session.transaction_status(), "idle");
        drop(self.session);
        self.cassie.shutdown();
    }
}

struct Observation {
    rows: u64,
    peak: u64,
}

impl BenchmarkObservation for Observation {
    fn cardinality(&self) -> u64 {
        self.rows
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        Some(self.peak)
    }
}
