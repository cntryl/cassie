//! Embedded maintenance against stationary 100,000-row Midge memory fixtures.

use std::{cell::Cell, hint::black_box, time::Instant};

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    BenchmarkObservation, CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_engine::runtime::RuntimeMetricsSnapshot;
use cassie_runtime::{controls::QueryCancellationHandle, QueryResult};
use serde_json::{json, Value as Json};

use super::workloads::{bench_document_write_batch_ranges, BENCH_DOCUMENT_WRITE_BATCH_ROWS};

#[path = "maintenance/oracles.rs"]
mod oracles;

const PREFLIGHT_ROWS: usize = 12;
const RETENTION_QUERY_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const ROLLUP_QUERY_BUDGET_BYTES: usize = 512 * 1024 * 1024;
const QUERY_PEAK_LIMIT_BYTES: usize = 16 * 1024 * 1024;
const STORAGE_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const MEMTABLE_BYTES: usize = 512 * 1024 * 1024;
const RETENTION_TABLE: &str = "bench_maintenance_retention";
const RETENTION_SQL: &str =
    "ENFORCE RETENTION POLICY bench_maintenance_retention_policy AT '2026-01-03T00:00:00Z'";
const ROLLUP_TABLE: &str = "bench_maintenance_rollup";
const ROLLUP_NAME: &str = "bench_maintenance_rollup_daily";

#[derive(Clone, Copy)]
enum Workload {
    Retention,
    Rollup,
}

impl Workload {
    fn table(self) -> &'static str {
        match self {
            Self::Retention => RETENTION_TABLE,
            Self::Rollup => ROLLUP_TABLE,
        }
    }

    fn case_labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Retention => ("retention_explicit_stationary", "100k-retention"),
            Self::Rollup => ("rollup_incremental_update", "100k-rollup"),
        }
    }

    fn case(self) -> StressCase {
        let (name, scale) = self.case_labels();
        StressCase::new(name, scale).runtime_contract(
            FixtureDeclaration::new(
                FixtureClass::Representative,
                super::FIXTURE_ROWS,
                format!("tier3_system_query/{name}/{scale}"),
            ),
            OperationUnit::Statement,
        )
    }

    fn statement(self, update: RollupAmount) -> (&'static str, &'static str) {
        match self {
            Self::Retention => (RETENTION_SQL, "ENFORCE RETENTION 0"),
            Self::Rollup => (update.sql(), "UPDATE 1"),
        }
    }

    fn preflight(self) {
        let fixture = Fixture::open(self, PREFLIGHT_ROWS);
        oracles::should_configure_the_query_budget_for_each_fixture(&fixture, self);
        match self {
            Self::Retention => {
                oracles::should_preserve_the_cutoff_row_given_a_complete_retention_scan(&fixture);
            }
            Self::Rollup => oracles::should_publish_only_the_updated_daily_rollup_group(&fixture),
        }
        fixture.finish();
    }

    fn evidence(self, case: StressCase, fixture: &Fixture) -> StressCase {
        match self {
            Self::Retention => case
                .metadata(
                    "source_rows_scanned_per_statement",
                    fixture.rows.to_string(),
                )
                .metadata("rows_skipped_per_statement", "2")
                .metadata("rows_deleted_per_statement", "0")
                .preflight_evidence("retention_complete_source_scan", "none"),
            Self::Rollup => case
                .parameter("source_amount_sql_type", "INTEGER")
                .metadata("source_rows_updated_per_statement", "1")
                .metadata("rollup_groups_recomputed_per_statement", "1")
                .metadata("preflight_rows_in_affected_group", "3")
                .preflight_evidence("rollup_incremental_time_series_group", "none"),
        }
    }
}

#[derive(Clone, Copy)]
enum RollupAmount {
    Low,
    High,
}

impl RollupAmount {
    fn for_call(call: u64) -> Self {
        if call.is_multiple_of(2) {
            Self::Low
        } else {
            Self::High
        }
    }

    fn sql(self) -> &'static str {
        match self {
            Self::Low => "UPDATE bench_maintenance_rollup SET amount = 2 WHERE id = 1",
            Self::High => "UPDATE bench_maintenance_rollup SET amount = 13 WHERE id = 1",
        }
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    oracles::should_assign_distinct_scales_to_separate_fixtures();
    for workload in [Workload::Retention, Workload::Rollup] {
        let case = workload.case();
        if !runner.is_enabled(&case) {
            continue;
        }
        let setup_started = Instant::now();
        workload.preflight();
        let fixture = Fixture::open(workload, super::FIXTURE_ROWS);
        let setup_ns = setup_started.elapsed().as_nanos().max(1);
        measure(runner, case, workload, &fixture, setup_ns);
        let count = fixture.query(&format!("SELECT COUNT(*) FROM {}", workload.table()));
        assert_eq!(
            count.rows(),
            &[vec![Value::Int64(i64::try_from(fixture.rows).unwrap())]]
        );
        drop(count);
        fixture.finish();
    }
}

fn measure(
    runner: &mut CassieStressRunner,
    case: StressCase,
    workload: Workload,
    fixture: &Fixture,
    setup_ns: u128,
) {
    let calls = Cell::new(0_u64);
    let before = fixture.snapshot();
    let generation = fixture.generation();
    let metrics = fixture.cassie.clone();
    let fixture_query_budget = fixture.cassie.runtime().limits().query_memory_budget_bytes;
    let case = workload
        .evidence(case, fixture)
        .metadata("setup_time_ns", setup_ns.to_string())
        .metadata("result_cardinality", "0")
        .parameter("fixture_storage_mode", "memory")
        .parameter(
            "fixture_write_batch_rows",
            BENCH_DOCUMENT_WRITE_BATCH_ROWS.to_string(),
        )
        .metadata(
            "fixture_query_budget_bytes",
            fixture_query_budget.to_string(),
        )
        .parameter("query_peak_limit_bytes", QUERY_PEAK_LIMIT_BYTES.to_string())
        .parameter(
            "storage_memory_budget_bytes",
            STORAGE_BUDGET_BYTES.to_string(),
        )
        .parameter("storage_memtable_size_bytes", MEMTABLE_BYTES.to_string())
        .parameter("plan_cache_policy", "invalidate_l1_in_setup_cf2_disabled")
        .parameter("row_and_lane_cache_budget_bytes", "0")
        .runtime_evidence(move || metrics.metrics());
    runner.measure_batch_with_setup(
        case,
        1,
        || {
            fixture.cassie.runtime().invalidate_plan_cache();
            let call = calls.get() + 1;
            calls.set(call);
            (
                workload.statement(RollupAmount::for_call(call)),
                QueryCancellationHandle::new(),
            )
        },
        |((sql, command), cancellation)| fixture.observe(sql, command, &cancellation),
    );
    assert_ne!(calls.get(), 0);
    assert_eq!(fixture.snapshot().plan_cache.hits, before.plan_cache.hits);
    match workload {
        Workload::Retention => {
            oracles::assert_retention_work(fixture, &before, generation, calls.get());
            oracles::assert_retention_rows(fixture);
        }
        Workload::Rollup => {
            oracles::assert_rollup_work(fixture, &before, generation, calls.get());
            oracles::assert_rollup_rows(fixture, RollupAmount::for_call(calls.get()));
        }
    }
}

struct Fixture {
    cassie: Cassie,
    session: CassieSession,
    table: &'static str,
    rows: u64,
}

impl Fixture {
    fn open(workload: Workload, rows: usize) -> Self {
        let mut config = CassieRuntimeConfig::default();
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        config.limits.cf2_plan_ttl_seconds = 0;
        config.limits.operator_feedback_enabled = false;
        config.limits.adaptive_execution_enabled = false;
        config.limits.lane_cache_max_bytes = 0;
        config.limits.row_cache_max_bytes = 0;
        config.limits.query_memory_budget_bytes = match workload {
            Workload::Retention => RETENTION_QUERY_BUDGET_BYTES,
            // CREATE ROLLUP materializes the initial full aggregate outside measurement.
            Workload::Rollup => ROLLUP_QUERY_BUDGET_BYTES,
        };
        config.storage_memory_budget_bytes = Some(STORAGE_BUDGET_BYTES);
        config.storage_memtable_size_bytes = Some(MEMTABLE_BYTES);
        let cassie =
            Cassie::new_in_memory_with_config(config).expect("open embedded maintenance fixture");
        let storage = cassie.midge.native_memory_configuration();
        assert_eq!(storage.mode, "memory");
        assert_eq!(storage.total, STORAGE_BUDGET_BYTES);
        assert_eq!(storage.memtable_limit, MEMTABLE_BYTES);
        cassie
            .startup()
            .expect("start embedded maintenance fixture");
        let session = cassie.create_session("root", None);
        let fixture = Self {
            cassie,
            session,
            table: workload.table(),
            rows: u64::try_from(rows).unwrap(),
        };
        fixture.seed(workload, rows);
        fixture
    }

    fn seed(&self, workload: Workload, rows: usize) {
        let schema = match workload {
            Workload::Retention => "id BIGINT NOT NULL, event_at TEXT",
            Workload::Rollup => {
                // SUM(INTEGER) is BIGINT and fits the incremental accumulator.
                // SUM(BIGINT) is NUMERIC and uses a full refresh.
                "id BIGINT NOT NULL, device TEXT NOT NULL, event_at TIMESTAMP NOT NULL, amount INTEGER NOT NULL"
            }
        };
        self.query(&format!("CREATE TABLE {} ({schema})", self.table));
        for range in bench_document_write_batch_ranges(rows) {
            let count = range.len();
            let documents = range
                .map(|ordinal| {
                    let id = ordinal + 1;
                    let payload = match workload {
                        Workload::Retention => retention_row(id),
                        Workload::Rollup => rollup_row(id),
                    };
                    (Some(format!("maintenance-{id:06}")), payload)
                })
                .collect();
            let wrote = self
                .cassie
                .midge
                .put_fresh_documents(self.table, documents)
                .expect("write embedded maintenance fixture batch");
            assert_eq!(wrote.len(), count);
        }
        match workload {
            Workload::Retention => {
                self.query("CREATE RETENTION POLICY bench_maintenance_retention_policy ON bench_maintenance_retention USING event_at RETAIN FOR '1 DaY'");
            }
            Workload::Rollup => {
                for ddl in [
                    "CREATE UNIQUE INDEX bench_maintenance_rollup_id ON bench_maintenance_rollup (id)",
                    "CREATE INDEX bench_maintenance_rollup_time ON bench_maintenance_rollup USING time_series (event_at) WITH (bucket_width = '1 day', partition_by = device)",
                    "CREATE ROLLUP bench_maintenance_rollup_daily ON bench_maintenance_rollup USING time_bucket('1 day', event_at) GROUP BY device AGGREGATES COUNT(*) AS total, SUM(amount) AS amount_sum, MIN(amount) AS amount_min, MAX(amount) AS amount_max",
                ] {
                    self.query(ddl);
                }
            }
        }
    }

    fn query(&self, sql: &str) -> QueryResult {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .unwrap_or_else(|error| panic!("embedded maintenance SQL {sql}: {error}"))
    }

    fn observe(
        &self,
        sql: &str,
        command: &str,
        cancellation: &QueryCancellationHandle,
    ) -> Observation {
        self.cassie
            .execute_sql_with_cancellation_converted(
                &self.session,
                sql,
                vec![],
                cancellation,
                |result, controls| {
                    assert_eq!(black_box(result.command()), command);
                    let rows = u64::try_from(result.row_count()).unwrap();
                    assert_eq!(rows, 0);
                    let peak = controls.peak_query_memory_bytes();
                    assert!(
                        (1..=QUERY_PEAK_LIMIT_BYTES).contains(&peak),
                        "request used {peak} bytes"
                    );
                    Ok(Observation {
                        rows,
                        peak: u64::try_from(peak).unwrap(),
                    })
                },
            )
            .unwrap_or_else(|error| panic!("timed embedded maintenance SQL {sql}: {error}"))
    }

    fn generation(&self) -> u64 {
        self.cassie.midge.collection_generation(self.table).unwrap()
    }

    fn snapshot(&self) -> RuntimeMetricsSnapshot {
        self.cassie.runtime().snapshot()
    }

    fn finish(self) {
        let snapshot = self.snapshot();
        assert_eq!(snapshot.execution_result_cache.hits, 0);
        assert_eq!(snapshot.execution_result_cache.entries, 0);
        let row_cache = self.cassie.midge.row_cache_metrics();
        assert_eq!(row_cache.hits, 0);
        assert_eq!(row_cache.max_bytes, 0);
        let lane_cache = self.cassie.midge.lane_cache_metrics();
        assert_eq!(lane_cache.hits, 0);
        assert_eq!(lane_cache.max_bytes, 0);
        assert_eq!(snapshot.query.current_accounted_memory_bytes, 0);
        assert_eq!(snapshot.runtime.running_queries, 0);
        assert_eq!(snapshot.runtime.active_operator_workers, 0);
        assert_eq!(self.session.transaction_status(), "idle");
        drop(self.session);
        self.cassie.shutdown();
    }
}

fn retention_row(id: usize) -> Json {
    let event_at = match id {
        1 => Some("2026-01-02T00:00:00Z"),
        2 => Some("2026-01-03T06:00:00Z"),
        3 | 4 => None,
        _ => Some("2026-01-04T03:00:00Z"),
    };
    json!({"id": id, "event_at": event_at})
}

fn rollup_row(id: usize) -> Json {
    let (device, event_at, amount) = match id {
        1 => ("selected", "2026-01-01T01:00:00Z", 2),
        2 => ("selected", "2026-01-01T02:00:00Z", 5),
        3 => ("selected", "2026-01-01T03:00:00Z", 9),
        _ => ("noise", "2026-02-01T01:00:00Z", 4),
    };
    json!({"id": id, "device": device, "event_at": event_at, "amount": amount})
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
