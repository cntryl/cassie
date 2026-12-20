//! Plans and runs the same five-relation join with a cold physical-plan cache.

use std::{cell::Cell, hint::black_box, time::Instant};

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    BenchmarkObservation, CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_engine::runtime::RuntimeMetricsSnapshot;
use cassie_runtime::{controls::QueryCancellationHandle, QueryResult};
use cassie_storage::adapter::QueryStorageRequest;
use serde_json::json;

use super::workloads::{bench_document_write_batch_ranges, BENCH_DOCUMENT_WRITE_BATCH_ROWS};

#[path = "planner/oracles.rs"]
mod oracles;

const FACT: &str = "bench_plan_fact";
const DIMENSIONS: [(&str, usize); 4] = [
    ("bench_plan_d64", 64),
    ("bench_plan_d32", 32),
    ("bench_plan_d16", 16),
    ("bench_plan_d08", 8),
];
const RESULT_ROWS: usize = 8;
// This fixture materializes the complete fact side and the merge join's keyed rows.
const QUERY_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const STORAGE_MEMORY_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const STORAGE_MEMTABLE_SIZE_BYTES: usize = 512 * 1024 * 1024;
const JOIN_SQL: &str = "SELECT bench_plan_fact.item_key, bench_plan_fact.row_id
    FROM bench_plan_fact
    JOIN bench_plan_d64 ON bench_plan_fact.item_key = bench_plan_d64.item_key
    JOIN bench_plan_d32 ON bench_plan_d64.item_key = bench_plan_d32.item_key
    JOIN bench_plan_d16 ON bench_plan_d32.item_key = bench_plan_d16.item_key
    JOIN bench_plan_d08 ON bench_plan_d16.item_key = bench_plan_d08.item_key
    ORDER BY bench_plan_fact.row_id";

pub(super) fn run(runner: &mut CassieStressRunner) {
    let explain = case("planner_cold_explain", OperationUnit::Plan);
    let query = case("planner_cold_join_query", OperationUnit::Query);
    let explain_selected = runner.is_enabled(&explain);
    let query_selected = runner.is_enabled(&query);
    if !explain_selected && !query_selected {
        return;
    }

    let started = Instant::now();
    let explain_sql = format!("EXPLAIN {JOIN_SQL}");
    preflight(&explain_sql, query_selected);
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session);
    oracles::should_start_the_measured_fixture_without_prior_join_execution(|| {
        cassie.runtime().snapshot()
    });
    let setup_ns = started.elapsed().as_nanos().max(1).to_string();
    if explain_selected {
        measure(
            runner,
            explain.metadata("setup_time_ns", setup_ns.clone()),
            &cassie,
            &session,
            &explain_sql,
            Statement::Explain,
        );
    }
    if query_selected {
        measure(
            runner,
            query.metadata("setup_time_ns", setup_ns),
            &cassie,
            &session,
            JOIN_SQL,
            Statement::Select,
        );
    }
    drop(session);
    cassie.shutdown();
}

fn case(workload: &str, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, "100k-5-relations").runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Representative,
            super::FIXTURE_ROWS,
            "tier3_system_query/100k-5-relations",
        ),
        unit,
    )
}

fn open() -> Cassie {
    let mut config = CassieRuntimeConfig::from_env().expect("planner benchmark runtime config");
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.query_memory_budget_bytes = QUERY_BUDGET_BYTES;
    config.limits.vectorized_joins_enabled = false;
    config.limits.operator_feedback_enabled = false;
    config.limits.adaptive_execution_enabled = false;
    config.storage_memory_budget_bytes = Some(STORAGE_MEMORY_BUDGET_BYTES);
    config.storage_memtable_size_bytes = Some(STORAGE_MEMTABLE_SIZE_BYTES);
    let cassie = Cassie::new_in_memory_with_config(config).expect("open planner memory fixture");
    let storage = cassie.midge.native_memory_configuration();
    assert_eq!(storage.mode, "memory");
    assert_eq!(storage.total, STORAGE_MEMORY_BUDGET_BYTES);
    assert_eq!(storage.memtable_limit, STORAGE_MEMTABLE_SIZE_BYTES);
    cassie.startup().expect("start planner memory fixture");
    cassie
}

fn seed(cassie: &Cassie, session: &CassieSession) {
    for (table, rows) in std::iter::once((FACT, super::FIXTURE_ROWS)).chain(DIMENSIONS) {
        let columns = if table == FACT {
            "item_key BIGINT NOT NULL, row_id BIGINT NOT NULL"
        } else {
            "item_key BIGINT NOT NULL"
        };
        execute(
            cassie,
            session,
            &format!("CREATE TABLE {table} ({columns})"),
        );
        for range in bench_document_write_batch_ranges(rows) {
            let count = range.len();
            let documents = range
                .map(|index| {
                    let key = index + 1;
                    let payload = if table == FACT {
                        json!({"item_key": key, "row_id": 24 + rows - index})
                    } else {
                        json!({"item_key": key})
                    };
                    (Some(format!("planner-{index}")), payload)
                })
                .collect();
            let inserted = cassie
                .midge
                .put_fresh_documents(table, documents)
                .expect("write planner fixture batch");
            assert_eq!(inserted.len(), count);
        }
        hydrate_stats(cassie, table, rows);
    }
}

fn hydrate_stats(cassie: &Cassie, table: &str, rows: usize) {
    let canonical = cassie.midge.canonical_collection_name(table);
    let controls = cassie.runtime().query_controls(Instant::now());
    let (stats, admission) = cassie
        .midge
        .rebuild_cardinality_stats_with_controls(&canonical, &controls.storage_request())
        .expect("rebuild exact planner fixture statistics")
        .into_parts();
    let expected = u64::try_from(rows).expect("fixture row count fits");
    assert!(stats.hydrated);
    assert_eq!(stats.row_count, expected);
    let key = stats.fields.get("item_key").expect("join key statistics");
    assert_eq!(key.sample_count, expected);
    assert_eq!(key.non_null_count, expected);
    assert_eq!(key.distinct_count, expected);
    assert_eq!(key.missing_count, 0);
    assert_eq!(key.null_count, 0);
    assert!(key.stale_reason.is_none());
    cassie.catalog.hydrate_cardinality_stats(&canonical, stats);
    drop(admission);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn preflight(explain_sql: &str, query_selected: bool) {
    // Verify plans and results on a separate instance so neither statement
    // warms the measured fixture's cache or mutates its runtime feedback.
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session);
    let before = cassie.runtime().snapshot();
    oracles::should_report_the_reordered_join_plan(|| execute(&cassie, &session, explain_sql));
    assert_case_metrics(&cassie, &session, &before, Statement::Explain, 1);
    if query_selected {
        let before = cassie.runtime().snapshot();
        cassie.runtime().invalidate_plan_cache();
        oracles::should_select_and_sort_all_join_matches(|| execute(&cassie, &session, JOIN_SQL));
        assert_case_metrics(&cassie, &session, &before, Statement::Select, 1);
    }
    drop(session);
    cassie.shutdown();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Statement {
    Explain,
    Select,
}

fn measure(
    runner: &mut CassieStressRunner,
    case: StressCase,
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    statement: Statement,
) {
    let is_select = statement == Statement::Select;
    let expected_rows = if is_select { RESULT_ROWS } else { 1 };
    let metrics = Cassie::clone(cassie);
    let calls = Cell::new(0_u64);
    let before = cassie.runtime().snapshot();
    let dimension_rows = DIMENSIONS.iter().map(|(_, rows)| rows).sum::<usize>();
    let case = case
        .parameter("benchmark_resource_profile", "planner_materialized_join_2g")
        .parameter("fixture_storage_mode", "memory")
        .parameter("fact_rows", super::FIXTURE_ROWS.to_string())
        .parameter("dimension_rows", "64,32,16,8")
        .parameter("total_dimension_rows", dimension_rows.to_string())
        .parameter(
            "total_fixture_rows",
            (super::FIXTURE_ROWS + dimension_rows).to_string(),
        )
        .parameter(
            "fixture_write_batch_rows",
            BENCH_DOCUMENT_WRITE_BATCH_ROWS.to_string(),
        )
        .parameter("query_budget_bytes", QUERY_BUDGET_BYTES.to_string())
        .parameter(
            "storage_memory_budget_bytes",
            STORAGE_MEMORY_BUDGET_BYTES.to_string(),
        )
        .parameter(
            "storage_memtable_size_bytes",
            STORAGE_MEMTABLE_SIZE_BYTES.to_string(),
        )
        .parameter("vectorized_joins_enabled", "false")
        .parameter(
            "plan_cache_policy",
            if is_select {
                "invalidate_l1_in_setup"
            } else {
                "explain_direct_compile"
            },
        )
        .metadata(
            "preflight_compile_misses_per_operation",
            u8::from(is_select).to_string(),
        )
        .metadata(
            "preflight_runtime_joins_per_operation",
            if is_select { "4" } else { "0" },
        )
        .metadata(
            "preflight_runtime_join_strategy",
            if is_select { "merge" } else { "not_executed" },
        )
        .preflight_evidence("runtime_join", "runtime-join-required")
        .runtime_evidence(move || metrics.metrics());
    runner.measure_batch_with_setup(
        case,
        1,
        || {
            if is_select {
                cassie.runtime().invalidate_plan_cache();
            }
            calls.set(calls.get() + 1);
            QueryCancellationHandle::new()
        },
        |cancellation| observe(cassie, session, sql, expected_rows, &cancellation),
    );
    assert_ne!(calls.get(), 0);
    assert_case_metrics(cassie, session, &before, statement, calls.get());
}

fn observe(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    expected_rows: usize,
    cancellation: &QueryCancellationHandle,
) -> Observation {
    cassie
        .execute_sql_with_cancellation_converted(
            session,
            sql,
            Vec::new(),
            cancellation,
            |result, controls| {
                black_box(result.rows());
                let rows = result.row_count();
                let peak = controls.peak_query_memory_bytes();
                assert_eq!(rows, expected_rows);
                assert!((1..=QUERY_BUDGET_BYTES).contains(&peak));
                Ok(Observation {
                    rows: u64::try_from(rows).expect("result count fits"),
                    peak: u64::try_from(peak).expect("query peak fits"),
                })
            },
        )
        .unwrap_or_else(|error| panic!("execute embedded planner workload {sql}: {error}"))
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

fn assert_case_metrics(
    cassie: &Cassie,
    session: &CassieSession,
    before: &RuntimeMetricsSnapshot,
    statement: Statement,
    calls: u64,
) {
    let after = cassie.runtime().snapshot();
    let executions = calls * u64::from(statement == Statement::Select);
    let joins = executions * 4;
    assert_eq!(after.plan_cache.hits, before.plan_cache.hits);
    assert_eq!(
        after.plan_cache.misses,
        before.plan_cache.misses + executions
    );
    assert_eq!(
        after.plan_cache.invalidations,
        before.plan_cache.invalidations + executions
    );
    assert_eq!(
        after.query_cache.l1_misses,
        before.query_cache.l1_misses + executions
    );
    assert_eq!(
        after.query_cache.l2_misses,
        before.query_cache.l2_misses + executions
    );
    assert_eq!(
        after.execution_result_cache.hits,
        before.execution_result_cache.hits
    );
    assert_eq!(after.execution_result_cache.entries, 0);
    assert_eq!(after.joins.executions, before.joins.executions + joins);
    assert_eq!(after.joins.merge_joins, before.joins.merge_joins + joins);
    assert_eq!(after.joins.fallback_joins, before.joins.fallback_joins);
    assert_eq!(
        after.joins.left_input_rows_total,
        before.joins.left_input_rows_total + joins * 8
    );
    assert_eq!(
        after.joins.right_input_rows_total,
        before.joins.right_input_rows_total + executions * 100_112
    );
    assert_eq!(
        after.joins.output_rows_total,
        before.joins.output_rows_total + joins * 8
    );
    if statement == Statement::Select {
        assert_eq!(after.joins.last_strategy, "merge");
        assert_eq!(after.joins.last_fallback_reason, "");
    }
    assert_eq!(after.query.current_accounted_memory_bytes, 0);
    assert_eq!(after.runtime.running_queries, 0);
    assert_eq!(after.runtime.active_operator_workers, 0);
    assert_eq!(session.transaction_status(), "idle");
}

fn execute(cassie: &Cassie, session: &CassieSession, sql: &str) -> QueryResult {
    cassie
        .execute_sql(session, sql, Vec::new())
        .unwrap_or_else(|error| panic!("execute planner fixture statement {sql}: {error}"))
}
