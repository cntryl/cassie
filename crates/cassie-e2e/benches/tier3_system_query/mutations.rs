//! Embedded conflict writes with typed payload and EXCLUDED argument construction.

use std::{cell::Cell, fmt::Write, time::Instant};

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    BenchmarkObservation, CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_engine::runtime::RuntimeMetricsSnapshot;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::QueryResult;
use serde_json::{json, Value as Json};

use super::workloads::{bench_document_write_batch_ranges, BENCH_DOCUMENT_WRITE_BATCH_ROWS};

#[path = "mutations/oracles.rs"]
mod oracles;

const TABLE: &str = "bench_mutation_upsert";
const INDEX: &str = "bench_mutation_upsert_id";
const TARGET_ID: i64 = 7;
const ROW_KEY: &str = "mutations-000007";
const PREFLIGHT_ROWS: usize = 12;
const DENSE_COLUMNS: usize = 40;
const EXTRA_COLUMNS: usize = 48;
const QUERY_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const QUERY_PEAK_LIMIT_BYTES: usize = 16 * 1024 * 1024;
const STORAGE_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const MEMTABLE_BYTES: usize = 512 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Workload {
    Compact,
    Wide,
}

impl Workload {
    const fn is_wide(self) -> bool {
        matches!(self, Self::Wide)
    }

    const fn scale(self) -> &'static str {
        match self {
            Self::Compact => "100k-upsert-compact",
            Self::Wide => "100k-upsert-wide",
        }
    }

    const fn schema_width(self) -> usize {
        if self.is_wide() {
            6 + EXTRA_COLUMNS
        } else {
            6
        }
    }

    const fn proposal_width(self) -> usize {
        if self.is_wide() {
            5 + DENSE_COLUMNS
        } else {
            5
        }
    }

    fn case(self) -> StressCase {
        StressCase::new("mutation_indexed_upsert", self.scale()).runtime_contract(
            FixtureDeclaration::new(
                FixtureClass::Representative,
                super::FIXTURE_ROWS,
                format!(
                    "tier3_system_query/mutation_indexed_upsert/{}",
                    self.scale()
                ),
            ),
            OperationUnit::Statement,
        )
    }

    fn table_sql(self) -> String {
        let mut sql = format!(
            r#"CREATE TABLE {TABLE} (id BIGINT NOT NULL,"display.label" TEXT NOT NULL,
            score BIGINT NOT NULL,doc JSONB DEFAULT '{{"fallback":1}}'::jsonb,
            note TEXT DEFAULT 'stock',spare TEXT"#
        );
        if self.is_wide() {
            for column in 0..EXTRA_COLUMNS {
                write!(sql, ",pad_{column:02} BIGINT").expect("write table schema");
            }
        }
        sql.push(')');
        sql
    }

    fn upsert_sql(self) -> String {
        let mut fields = String::from(r#"id,"display.label",score,doc,note"#);
        let mut values = format!("{TARGET_ID},$1,$2,NULL,DEFAULT");
        let mut assignments = String::from(
            r#""display.label"=EXCLUDED."display.label",score=EXCLUDED.score,
            doc=EXCLUDED.doc,note=EXCLUDED.note,spare=EXCLUDED.spare"#,
        );
        let mut returning =
            String::from(r#"id,"display.label" AS label,score,doc IS NULL AS sql_null,note,spare"#);
        if self.is_wide() {
            for column in 0..DENSE_COLUMNS {
                write!(fields, ",pad_{column:02}").expect("write proposal field");
                values.push_str(if column + 1 == DENSE_COLUMNS {
                    ",$2"
                } else {
                    ",41"
                });
            }
            assignments.push_str(",pad_39=EXCLUDED.pad_39");
            returning.push_str(",pad_39 AS dense_field");
        }
        format!(
            "INSERT INTO {TABLE} ({fields}) VALUES ({values}) ON CONFLICT (id)              DO UPDATE SET {assignments} RETURNING {returning}"
        )
    }
}

#[derive(Clone, Copy)]
enum Proposal {
    Low,
    High,
}

impl Proposal {
    const fn for_call(call: u64) -> Self {
        if call.is_multiple_of(2) {
            Self::Low
        } else {
            Self::High
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Low => "west",
            Self::High => "east",
        }
    }

    const fn score(self) -> i64 {
        match self {
            Self::Low => 11,
            Self::High => 29,
        }
    }

    fn arguments(self) -> Vec<Value> {
        vec![
            Value::String(self.label().to_owned()),
            Value::Int64(self.score()),
        ]
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    for workload in [Workload::Compact, Workload::Wide] {
        let case = workload.case();
        if !runner.is_enabled(&case) {
            continue;
        }
        let setup_started = Instant::now();
        let preflight = Fixture::open(workload, PREFLIGHT_ROWS, true);
        oracles::should_update_the_reserved_row_using_the_proposed_values(&preflight);
        preflight.finish();

        let fixture = Fixture::open(workload, super::FIXTURE_ROWS, false);
        oracles::assert_reserved_owner(&fixture);
        oracles::assert_stored_row(&fixture, Proposal::Low);
        let setup_ns = setup_started.elapsed().as_nanos().max(1);
        measure(runner, case, &fixture, setup_ns);
        let count = fixture.query(&format!("SELECT COUNT(*) FROM {TABLE}"), vec![]);
        assert_eq!(
            count.rows(),
            &[vec![Value::Int64(
                i64::try_from(super::FIXTURE_ROWS).expect("fixture count fits i64")
            )]]
        );
        drop(count);
        fixture.finish();
    }
}

fn measure(runner: &mut CassieStressRunner, case: StressCase, fixture: &Fixture, setup_ns: u128) {
    let calls = Cell::new(0_u64);
    let before = fixture.work();
    let cassie = fixture.cassie.clone();
    let case = case
        .metadata("setup_time_ns", setup_ns.to_string())
        .metadata("result_cardinality", "1")
        .metadata("source_rows_updated_per_statement", "1")
        .metadata("native_query_scan_entries_per_statement", "0")
        .metadata(
            "preflight_post_commit_scan_entries_per_statement",
            PREFLIGHT_ROWS.to_string(),
        )
        .metadata("preflight_reservation_owner", ROW_KEY)
        .metadata("preflight_arbiter_index", INDEX)
        .parameter("fixture_storage_mode", "memory")
        .parameter(
            "fixture_source_columns",
            fixture.workload.schema_width().to_string(),
        )
        .parameter(
            "proposed_columns",
            fixture.workload.proposal_width().to_string(),
        )
        .parameter(
            "fixture_write_batch_rows",
            BENCH_DOCUMENT_WRITE_BATCH_ROWS.to_string(),
        )
        .parameter("query_budget_bytes", QUERY_BUDGET_BYTES.to_string())
        .parameter("query_peak_limit_bytes", QUERY_PEAK_LIMIT_BYTES.to_string())
        .parameter(
            "storage_memory_budget_bytes",
            STORAGE_BUDGET_BYTES.to_string(),
        )
        .parameter("storage_memtable_size_bytes", MEMTABLE_BYTES.to_string())
        .parameter("plan_cache_policy", "invalidate_l1_in_setup_cf2_disabled")
        .parameter("row_and_lane_cache_budget_bytes", "0")
        .preflight_evidence("unique_scalar_reservation", "none")
        .runtime_evidence(move || cassie.metrics());
    runner.measure_batch_with_setup(
        case,
        1,
        || {
            fixture.cassie.runtime().invalidate_plan_cache();
            let call = calls.get() + 1;
            calls.set(call);
            let proposal = Proposal::for_call(call);
            (
                proposal,
                proposal.arguments(),
                QueryCancellationHandle::new(),
            )
        },
        |(proposal, arguments, cancellation)| fixture.observe(proposal, arguments, &cancellation),
    );
    assert_ne!(calls.get(), 0);
    oracles::assert_work(&before, &fixture.work(), calls.get(), 0);
    oracles::assert_reserved_owner(fixture);
    oracles::assert_stored_row(fixture, Proposal::for_call(calls.get()));
}

struct Fixture {
    cassie: Cassie,
    session: CassieSession,
    workload: Workload,
    upsert_sql: String,
}

impl Fixture {
    fn open(workload: Workload, rows: usize, preflight: bool) -> Self {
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
        let cassie =
            Cassie::new_in_memory_with_config(config).expect("open embedded mutation fixture");
        let storage = cassie.midge.native_memory_configuration();
        assert_eq!(storage.mode, "memory");
        assert_eq!(storage.total, STORAGE_BUDGET_BYTES);
        assert_eq!(storage.memtable_limit, MEMTABLE_BYTES);
        cassie.startup().expect("start embedded mutation fixture");
        let session = cassie.create_session("root", None);
        let fixture = Self {
            cassie,
            session,
            workload,
            upsert_sql: workload.upsert_sql(),
        };
        fixture.seed(rows, preflight);
        let metadata = fixture
            .cassie
            .midge
            .projection_metadata(TABLE)
            .expect("read mutation fixture row count")
            .expect("mutation fixture row count is published");
        assert_eq!(
            metadata.hashes.rows.row_count,
            u64::try_from(rows).expect("fixture row count fits u64")
        );
        fixture
    }

    fn seed(&self, rows: usize, preflight: bool) {
        self.query(&self.workload.table_sql(), vec![]);
        for range in bench_document_write_batch_ranges(rows) {
            let count = range.len();
            let documents = range
                .map(|ordinal| {
                    let id = i64::try_from(ordinal + 1).expect("fixture identity fits i64");
                    let payload = if id == TARGET_ID {
                        self.target_payload(preflight)
                    } else {
                        json!({"id": id, "display.label": "cold", "score": 0})
                    };
                    (Some(format!("mutations-{id:06}")), payload)
                })
                .collect();
            let wrote = self
                .cassie
                .midge
                .put_fresh_documents(TABLE, documents)
                .expect("write embedded mutation fixture batch");
            assert_eq!(wrote.len(), count);
        }
        self.query(
            &format!("CREATE UNIQUE INDEX {INDEX} ON {TABLE} (id)"),
            vec![],
        );
    }

    fn target_payload(&self, preflight: bool) -> Json {
        let mut payload = json!({
            "id": TARGET_ID,
            "display.label": Proposal::Low.label(),
            "score": Proposal::Low.score(),
            "note": "stock",
            "spare": null,
        });
        if preflight {
            payload["note"] = json!("stale");
            payload["doc"] = json!({"seed": 0});
            payload["spare"] = json!("seed");
        }
        if self.workload.is_wide() {
            for column in 0..DENSE_COLUMNS - 1 {
                payload[format!("pad_{column:02}")] = json!(41);
            }
            payload["pad_39"] = json!(Proposal::Low.score());
        }
        payload
    }

    fn query(&self, sql: &str, arguments: Vec<Value>) -> QueryResult {
        self.cassie
            .execute_sql(&self.session, sql, arguments)
            .unwrap_or_else(|error| panic!("embedded mutation SQL {sql}: {error}"))
    }

    fn upsert(&self, proposal: Proposal) -> QueryResult {
        self.cassie.runtime().invalidate_plan_cache();
        self.query(&self.upsert_sql, proposal.arguments())
    }

    fn observe(
        &self,
        proposal: Proposal,
        arguments: Vec<Value>,
        cancellation: &QueryCancellationHandle,
    ) -> Observation {
        self.cassie
            .execute_sql_with_cancellation_converted(
                &self.session,
                &self.upsert_sql,
                arguments,
                cancellation,
                |result, controls| {
                    oracles::assert_returned_row(&result, self.workload, proposal);
                    let peak = controls.peak_query_memory_bytes();
                    assert!(
                        (1..=QUERY_PEAK_LIMIT_BYTES).contains(&peak),
                        "upsert used {peak} accounted bytes"
                    );
                    Ok(Observation {
                        cardinality: u64::try_from(result.row_count()).expect("row count fits u64"),
                        peak: u64::try_from(peak).expect("request peak fits u64"),
                    })
                },
            )
            .unwrap_or_else(|error| panic!("timed embedded upsert: {error}"))
    }

    fn work(&self) -> Work {
        Work {
            generation: self
                .cassie
                .midge
                .collection_generation(TABLE)
                .expect("read mutation generation"),
            native_scan_entries: self.cassie.midge.query_scan_entries_for_diagnostics(),
            runtime: self.cassie.runtime().snapshot(),
        }
    }

    fn finish(self) {
        let snapshot = self.cassie.runtime().snapshot();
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

struct Work {
    generation: u64,
    native_scan_entries: u64,
    runtime: RuntimeMetricsSnapshot,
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
