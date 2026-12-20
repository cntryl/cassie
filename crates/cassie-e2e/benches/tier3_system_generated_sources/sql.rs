//! Run quoted column references through parsing and embedded execution.
use std::num::NonZeroUsize;
use std::time::Instant;

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_bench_support::stress::CassieStressRunner;
use cassie_runtime::controls::QueryCancellationHandle;

use super::request_memory::{check_retired, should_materialize_expected_rows, Observation};

const BUDGET: usize = 16 * 1024 * 1024;
const RESULT_ROWS: u64 = 16;
const COLUMN_NAMES: [&str; 2] = ["Out.Col", "Next"];

fn open() -> Cassie {
    let mut config = CassieRuntimeConfig::from_env().expect("quoted projection benchmark config");
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.plan_cache_entries = 1;
    config.limits.query_memory_budget_bytes = BUDGET;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(BUDGET);
    let cassie = Cassie::new_in_memory_with_config(config).expect("quoted projection fixture");
    cassie.startup().expect("quoted projection startup");
    cassie
}

fn statement_cache_counts(cassie: &Cassie) -> (u64, u64) {
    let metrics = cassie.metrics();
    let count = |name: &str| {
        metrics["runtime"][name]
            .as_u64()
            .expect("statement cache metric")
    };
    (
        count("statement_cache_hits"),
        count("statement_cache_misses"),
    )
}

fn project(cassie: &Cassie, session: &CassieSession, sql: &str, expected: &[Vec<Value>]) -> u64 {
    cassie
        .execute_sql_with_cancellation_converted(
            session,
            sql,
            vec![],
            &QueryCancellationHandle::new(),
            |result, controls| {
                assert!(result
                    .columns()
                    .iter()
                    .map(|column| column.name.as_str())
                    .eq(COLUMN_NAMES));
                assert_eq!(result.rows(), expected);
                let peak = controls.peak_query_memory_bytes();
                assert!((1..=BUDGET).contains(&peak));
                Ok(u64::try_from(peak).expect("memory peak fits u64"))
            },
        )
        .expect("quoted projection")
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    let case = super::generated_case("sql_quoted_projection");
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let variants = [0_i64, 1].map(|remainder| {
        let sql = format!(
            r#"SELECT src."value" AS "Out.Col", src.value + 1 AS "Next" FROM generate_series(1,{}) src(value) WHERE src.value % 2 = {remainder} LIMIT {RESULT_ROWS}"#,
            super::ROWS
        );
        let first = if remainder == 0 { 2 } else { 1 };
        let expected = (first..first + 32)
            .step_by(2)
            .map(|value| vec![Value::Int64(value), Value::Int64(value + 1)])
            .collect::<Vec<_>>();
        (sql, expected)
    });
    let preflight = open();
    let session = preflight.create_session("benchmark", None);
    let [even_path, odd_path] = variants.each_ref().map(|(sql, expected)| {
        should_materialize_expected_rows(&preflight, &session, sql, expected, BUDGET)
    });
    assert_eq!(
        even_path.selected_access_path(),
        odd_path.selected_access_path()
    );
    assert_eq!(even_path.fallback_reason(), odd_path.fallback_reason());
    drop(session);
    preflight.shutdown();

    // Keep validation separate from the measured cache.
    let cassie = open();
    let session = cassie.create_session("benchmark", None);
    let (hits_before, misses_before) = statement_cache_counts(&cassie);
    let metrics = cassie.clone();
    let mut completed = 0;
    // Alternate texts to displace the preceding parse from the single slot.
    // Each invocation times two queries and reports their greater peak.
    runner.measure_batch(
        case.parameter("statement_cache_entries", "1")
            .parameter("shared_budget_bytes", BUDGET.to_string())
            .parameter("query_budget_bytes", BUDGET.to_string())
            .metadata("setup_time_ns", started.elapsed().as_nanos().to_string())
            .preflight_evidence(
                even_path.selected_access_path(),
                even_path.fallback_reason(),
            )
            .runtime_evidence(move || metrics.metrics()),
        2,
        || {
            let [even_peak, odd_peak] = variants
                .each_ref()
                .map(|(sql, expected)| project(&cassie, &session, sql, expected));
            completed += 2;
            Observation {
                rows: RESULT_ROWS,
                peak_bytes: even_peak.max(odd_peak),
            }
        },
    );
    let (hits, misses) = statement_cache_counts(&cassie);
    assert_eq!(
        hits, hits_before,
        "quoted projection reused a parsed statement"
    );
    assert_eq!(misses - misses_before, completed);
    check_retired(&cassie, BUDGET);
    cassie.shutdown();
}
