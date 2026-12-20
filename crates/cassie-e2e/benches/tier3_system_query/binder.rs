//! Cold SQL binding with wide aliases and a correlated materialized cohort.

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

#[path = "binder/oracles.rs"]
mod oracles;

const TABLE: &str = "bench_binder_rows";
const INDEX: &str = "binder_cohort_idx";
const COHORT: i64 = 7;
const COHORT_IDS: [usize; 8] = [11, 29, 53, 97, 193, 389, 769, 1_009];
const COHORT_ROWS: u64 = COHORT_IDS.len() as u64;
const METRIC_COLUMNS: usize = 16;
const PREFLIGHT_ROWS: usize = 1_024;
const QUERY_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const STORAGE_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const MEMTABLE_BYTES: usize = 512 * 1024 * 1024;
const SOURCE_SQL: &str = "SELECT id, metric_01, metric_16 FROM bench_binder_rows WHERE cohort = $1";
const SCOPED_SQL: &str = "WITH bound_inputs AS MATERIALIZED (
    SELECT id, metric_01, metric_16 FROM bench_binder_rows WHERE cohort = $1
    ) SELECT o.row_key AS selected_id,
         EXISTS (SELECT i.probe_key FROM bound_inputs AS i(probe_key, probe_value, probe_backup)
                 WHERE i.probe_key = o.row_key AND i.probe_value >= 10000) AS qualified,
         COALESCE(o.preferred, o.backup) AS effective
    FROM bound_inputs AS o(row_key, preferred, backup) ORDER BY selected_id";

#[derive(Clone, Copy)]
enum Workload {
    WideAlias,
    CorrelatedCte,
}

impl Workload {
    fn case(self) -> StressCase {
        let name = match self {
            Self::WideAlias => "binder_cold_wide_alias",
            Self::CorrelatedCte => "binder_cold_correlated_cte",
        };
        StressCase::new(name, "100k-binder").runtime_contract(
            FixtureDeclaration::new(
                FixtureClass::Representative,
                super::FIXTURE_ROWS,
                "tier3_system_query/100k-binder",
            ),
            OperationUnit::Query,
        )
    }

    fn sql(self) -> String {
        match self {
            Self::WideAlias => wide_alias_sql(),
            Self::CorrelatedCte => SCOPED_SQL.to_owned(),
        }
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    let selected = [Workload::WideAlias, Workload::CorrelatedCte]
        .into_iter()
        .filter(|workload| runner.is_enabled(&workload.case()))
        .map(|workload| (workload, workload.sql()))
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return;
    }

    let setup_started = Instant::now();
    preflight(&selected);
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session, super::FIXTURE_ROWS);
    let setup_ns = setup_started.elapsed().as_nanos().max(1).to_string();

    for (workload, sql) in selected {
        measure(
            runner,
            workload.case().metadata("setup_time_ns", setup_ns.clone()),
            &cassie,
            &session,
            &sql,
        );
    }

    let count = execute(
        &cassie,
        &session,
        "SELECT COUNT(*) FROM bench_binder_rows",
        vec![],
    );
    let rows = i64::try_from(super::FIXTURE_ROWS).expect("fixture count fits BIGINT");
    assert_eq!(count.rows(), &[vec![Value::Int64(rows)]]);
    drop(count);
    assert_released(&cassie, &session);
    drop(session);
    cassie.shutdown();
}

fn wide_alias_sql() -> String {
    let aliases = (1..=METRIC_COLUMNS)
        .map(|slot| format!("reading_{slot:02}"))
        .collect::<Vec<_>>();
    let projection = aliases
        .iter()
        .rev()
        .map(|alias| format!("d.{alias}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT d.row_key, {projection} FROM {TABLE} AS d(row_key, cohort_key, {})
         WHERE d.cohort_key = $1",
        aliases.join(", ")
    )
}

fn open() -> Cassie {
    let mut config = CassieRuntimeConfig::from_env().expect("binder benchmark runtime config");
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.cf2_plan_ttl_seconds = 0;
    config.limits.operator_feedback_enabled = false;
    config.limits.adaptive_execution_enabled = false;
    config.limits.query_memory_budget_bytes = QUERY_BUDGET_BYTES;
    config.storage_memory_budget_bytes = Some(STORAGE_BUDGET_BYTES);
    config.storage_memtable_size_bytes = Some(MEMTABLE_BYTES);
    let cassie = Cassie::new_in_memory_with_config(config).expect("open binder memory fixture");
    let storage = cassie.midge.native_memory_configuration();
    assert_eq!(storage.mode, "memory");
    assert_eq!(storage.total, STORAGE_BUDGET_BYTES);
    assert_eq!(storage.memtable_limit, MEMTABLE_BYTES);
    cassie.startup().expect("start binder memory fixture");
    cassie
}

fn seed(cassie: &Cassie, session: &CassieSession, rows: usize) {
    let fields: [String; METRIC_COLUMNS] =
        std::array::from_fn(|slot| format!("metric_{:02}", slot + 1));
    let declarations = fields
        .iter()
        .map(|field| format!("{field} BIGINT"))
        .collect::<Vec<_>>()
        .join(", ");
    execute(
        cassie,
        session,
        &format!("CREATE TABLE {TABLE} (id BIGINT NOT NULL, cohort BIGINT, {declarations})"),
        vec![],
    );
    for range in bench_document_write_batch_ranges(rows) {
        let count = range.len();
        let documents = range
            .map(|ordinal| {
                let id = ordinal + 1;
                (Some(format!("binder-{id:06}")), source_row(id, &fields))
            })
            .collect();
        let inserted = cassie
            .midge
            .put_fresh_documents(TABLE, documents)
            .expect("write fresh binder rows");
        assert_eq!(inserted.len(), count);
    }
    execute(
        cassie,
        session,
        &format!("CREATE INDEX {INDEX} ON {TABLE}(cohort)"),
        vec![],
    );
}

fn source_row(id: usize, fields: &[String]) -> Json {
    // Only the fixture cohort needs populated wide values. Other rows retain
    // the schema and a different index key without the wide row payload.
    if !COHORT_IDS.contains(&id) {
        return json!({"id": id, "cohort": 0});
    }
    let mut payload = serde_json::Map::from_iter([
        ("id".to_owned(), json!(id)),
        ("cohort".to_owned(), json!(COHORT)),
    ]);
    for (slot, name) in fields.iter().enumerate() {
        if slot != 0 || id >= 100 {
            payload.insert(name.clone(), json!(100 * id + slot + 1));
        }
    }
    Json::Object(payload)
}

fn preflight(selected: &[(Workload, String)]) {
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session, PREFLIGHT_ROWS);
    for (workload, sql) in selected {
        let planned_sql: &str = match workload {
            Workload::WideAlias => sql,
            Workload::CorrelatedCte => {
                assert!(sql.contains(SOURCE_SQL), "materialized index producer");
                SOURCE_SQL
            }
        };
        let explain = format!("EXPLAIN {planned_sql}");
        oracles::should_select_the_named_scalar_index(INDEX, || {
            execute(&cassie, &session, &explain, bound_cohort())
        });
        let before = cassie.runtime().snapshot();
        cassie.runtime().invalidate_plan_cache();
        let query = || execute(&cassie, &session, sql, bound_cohort());
        match workload {
            Workload::WideAlias => {
                oracles::should_return_the_positional_aliases_in_projection_order(query);
            }
            Workload::CorrelatedCte => {
                oracles::should_bind_correlated_cte_aliases_and_conditional_outputs(query);
            }
        }
        assert_metrics(&cassie, &before, 1);
        assert_released(&cassie, &session);
    }
    drop(session);
    cassie.shutdown();
}

fn measure(
    runner: &mut CassieStressRunner,
    case: StressCase,
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
) {
    let metrics = Cassie::clone(cassie);
    let calls = Cell::new(0_u64);
    let before = cassie.runtime().snapshot();
    runner.measure_batch_with_setup(
        case.parameter("fixture_storage_mode", "memory")
            .parameter("fixture_source_columns", (METRIC_COLUMNS + 2).to_string())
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
            .metadata("preflight_compile_misses_per_operation", "1")
            .metadata("preflight_index_seeks_per_operation", "1")
            .metadata("scope_candidate_count", COHORT_ROWS.to_string())
            .preflight_evidence("index_seek", "none")
            .runtime_evidence(move || metrics.metrics()),
        1,
        || {
            cassie.runtime().invalidate_plan_cache();
            calls.set(calls.get() + 1);
            (bound_cohort(), QueryCancellationHandle::new())
        },
        |(params, cancellation)| observe(cassie, session, sql, params, &cancellation),
    );
    assert_ne!(calls.get(), 0);
    assert_metrics(cassie, &before, calls.get());
    assert_released(cassie, session);
}

fn observe(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    params: Vec<Value>,
    cancellation: &QueryCancellationHandle,
) -> Observation {
    cassie
        .execute_sql_with_cancellation_converted(
            session,
            sql,
            params,
            cancellation,
            |result, controls| {
                black_box(result.rows());
                let rows = u64::try_from(result.row_count()).expect("result count fits u64");
                let peak = controls.peak_query_memory_bytes();
                assert_eq!(rows, COHORT_ROWS);
                assert!((1..=QUERY_BUDGET_BYTES).contains(&peak));
                Ok(Observation {
                    rows,
                    peak: u64::try_from(peak).expect("query peak fits u64"),
                })
            },
        )
        .unwrap_or_else(|error| panic!("execute embedded binder workload {sql}: {error}"))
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

fn assert_metrics(cassie: &Cassie, before: &RuntimeMetricsSnapshot, calls: u64) {
    let after = cassie.runtime().snapshot();
    assert_eq!(after.plan_cache.hits, before.plan_cache.hits);
    assert_eq!(after.plan_cache.misses - before.plan_cache.misses, calls);
    assert_eq!(
        after.plan_cache.invalidations - before.plan_cache.invalidations,
        calls
    );
    assert_eq!(
        after.query_cache.l1_misses - before.query_cache.l1_misses,
        calls
    );
    assert_eq!(
        after.query_cache.l2_misses - before.query_cache.l2_misses,
        calls
    );
    assert_eq!(after.query_cache.l1_hits, before.query_cache.l1_hits);
    assert_eq!(after.query_cache.l2_hits, before.query_cache.l2_hits);
    let reads = after.read_paths;
    let prior_reads = &before.read_paths;
    assert_eq!(reads.collection_scans, prior_reads.collection_scans);
    assert_eq!(reads.point_lookup_scans, prior_reads.point_lookup_scans);
    assert_eq!(reads.prefix_scans, prior_reads.prefix_scans);
    assert_eq!(reads.range_scans, prior_reads.range_scans);
    assert_eq!(reads.ordered_scans, prior_reads.ordered_scans);
    assert_eq!(reads.index_seek_scans - prior_reads.index_seek_scans, calls);
    assert_eq!(reads.last_index_scan_mode, "index_seek");
    assert_eq!(
        reads.last_index_scan_collection,
        cassie.midge.canonical_collection_name(TABLE)
    );
    assert_eq!(
        reads.last_index_scan_index,
        cassie.midge.canonical_collection_name(INDEX)
    );
    assert_eq!(reads.last_index_scan_rows, COHORT_ROWS);
}

fn assert_released(cassie: &Cassie, session: &CassieSession) {
    let snapshot = cassie.runtime().snapshot();
    assert_eq!(snapshot.execution_result_cache.hits, 0);
    assert_eq!(snapshot.execution_result_cache.entries, 0);
    assert_eq!(snapshot.query.current_accounted_memory_bytes, 0);
    assert_eq!(snapshot.runtime.running_queries, 0);
    assert_eq!(snapshot.runtime.active_operator_workers, 0);
    assert_eq!(session.transaction_status(), "idle");
}

fn bound_cohort() -> Vec<Value> {
    vec![Value::Int64(COHORT)]
}

fn execute(cassie: &Cassie, session: &CassieSession, sql: &str, params: Vec<Value>) -> QueryResult {
    cassie
        .execute_sql(session, sql, params)
        .unwrap_or_else(|error| panic!("execute binder fixture statement {sql}: {error}"))
}
