//! The same unseeded 100k source with explicit per-workload memory limits.
use std::num::NonZeroUsize;
use std::time::Instant;

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_bench_support::stress;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;

const MIB: usize = 1 << 20;
const DENIED_BYTES: usize = 64 * 1024;

fn expected_projection() -> Vec<Vec<Value>> {
    (1_i64..=1024)
        .map(|position| {
            let even = 2 * position;
            let label = if position % 4 == 0 {
                Value::Null
            } else {
                Value::String(even.to_string())
            };
            vec![Value::Int64(even), label]
        })
        .collect()
}

fn should_refuse_without_leaking_shared_memory(sql: &str, local_bytes: usize) {
    // Arrange
    let cassie = open(local_bytes, DENIED_BYTES);
    let session = cassie.create_session("benchmark", None);

    // Act
    let refused = cassie.execute_sql(&session, sql, vec![]);

    // Assert
    let Err(CassieError::ResourceLimit(message)) = refused else {
        panic!("expected a shared memory refusal, got {refused:?}");
    };
    let (requested, budget) = message
        .strip_prefix("query memory budget exceeded: ")
        .and_then(|amounts| amounts.split_once(" > "))
        .unwrap_or_else(|| panic!("expected a query memory limit, got {message}"));
    assert_eq!(budget.parse::<usize>(), Ok(DENIED_BYTES));
    assert!(requested.parse::<usize>().expect("requested bytes") > DENIED_BYTES);
    check_retired(&cassie, DENIED_BYTES);
    cassie.shutdown();
}

pub(super) fn check_retired(cassie: &Cassie, shared_bytes: usize) {
    let snapshot = cassie.runtime().snapshot();
    let query = &snapshot.query;
    let cap = u64::try_from(shared_bytes).expect("shared budget fits u64");
    assert_eq!(query.shared_memory_budget_bytes, Some(cap));
    assert!((1..=cap).contains(&query.shared_peak_accounted_memory_bytes));
    assert_eq!(query.current_accounted_memory_bytes, 0);
    assert_eq!(query.shared_current_accounted_memory_bytes, 0);
    assert_eq!(snapshot.execution_result_cache.hits, 0);
    assert_eq!(snapshot.runtime.running_queries, 0);
}

pub(super) fn should_materialize_expected_rows(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    expected: &[Vec<Value>],
    shared_bytes: usize,
) -> stress::PreflightEvidence {
    // Arrange
    let plan = cassie
        .explain_sql_with_cancellation_converted(
            session,
            &format!("EXPLAIN ANALYZE {sql}"),
            vec![],
            &QueryCancellationHandle::new(),
            |output, _| Ok(output.into_parts().1),
        )
        .expect("analyze generated SQL");
    let evidence = stress::PreflightEvidence::new(
        &plan.summary().access_path,
        &plan.diagnostics().fallback_reason,
    );
    assert_eq!(evidence.selected_access_path(), "table_function");
    assert_eq!(plan.diagnostics().access_path_reason, "table-function");
    assert_eq!(evidence.fallback_reason(), "none");
    assert_eq!(
        plan.analyze().expect("executed plan").actual_rows,
        expected.len()
    );
    drop(plan);

    // Act
    let result = cassie
        .execute_sql(session, sql, vec![])
        .expect("bounded query");

    // Assert
    assert_eq!(result.rows(), expected);
    let held = cassie.runtime().snapshot().query;
    assert!(held.current_accounted_memory_bytes > 0);
    assert!(held.shared_current_accounted_memory_bytes >= held.current_accounted_memory_bytes);
    drop(result);
    check_retired(cassie, shared_bytes);
    evidence
}

pub(super) fn open(local_bytes: usize, shared_bytes: usize) -> Cassie {
    let mut config = CassieRuntimeConfig::from_env().expect("request benchmark config");
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.parallel_aggregation_workers = 1;
    config.limits.query_memory_budget_bytes = local_bytes;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(shared_bytes);
    let cassie = Cassie::new_in_memory_with_config(config).expect("generated source fixture");
    cassie.startup().expect("request benchmark startup");
    cassie
}

pub(super) struct Observation {
    pub(super) rows: u64,
    pub(super) peak_bytes: u64,
}

impl stress::BenchmarkObservation for Observation {
    fn cardinality(&self) -> u64 {
        self.rows
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        Some(self.peak_bytes)
    }
}

fn measure(
    runner: &mut stress::CassieStressRunner,
    workload: &str,
    projection: &str,
    suffix: &str,
    shared_bytes: usize,
    expected: impl FnOnce() -> Vec<Vec<Value>>,
) {
    let case = super::generated_case(workload);
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let sql = format!(
        "SELECT {projection} FROM generate_series(1,{}) s(value){suffix}",
        super::ROWS
    );
    let local_bytes = shared_bytes * 2;
    should_refuse_without_leaking_shared_memory(&sql, local_bytes);
    let cassie = open(local_bytes, shared_bytes);
    let session = cassie.create_session("benchmark", None);
    let expected = expected();
    let path = should_materialize_expected_rows(&cassie, &session, &sql, &expected, shared_bytes);
    let metrics = cassie.clone();

    runner.measure_batch(
        case.parameter("shared_budget_bytes", shared_bytes.to_string())
            .parameter("query_budget_bytes", local_bytes.to_string())
            .parameter("refused_shared_budget_bytes", DENIED_BYTES.to_string())
            .metadata("setup_time_ns", started.elapsed().as_nanos().to_string())
            .preflight_evidence(path.selected_access_path(), path.fallback_reason())
            .runtime_evidence(move || metrics.metrics()),
        1,
        || {
            cassie
                .execute_sql_with_cancellation_converted(
                    &session,
                    &sql,
                    vec![],
                    &QueryCancellationHandle::new(),
                    |result, controls| {
                        assert_eq!(result.rows(), expected);
                        let peak = controls.peak_query_memory_bytes();
                        assert!((1..=shared_bytes).contains(&peak));
                        Ok(Observation {
                            rows: u64::try_from(result.row_count()).expect("result length"),
                            peak_bytes: u64::try_from(peak).expect("peak bytes"),
                        })
                    },
                )
                .expect("generated query within both budgets")
        },
    );
    check_retired(&cassie, shared_bytes);
    cassie.shutdown();
}

pub(super) fn run(runner: &mut stress::CassieStressRunner) {
    measure(
        runner,
        "retained_projection",
        "value, CASE WHEN value % 8 = 0 THEN NULL ELSE value::text END AS label",
        " WHERE value % 2 = 0 LIMIT 1024",
        12 * MIB,
        expected_projection,
    );
    // Generated rows skip the collection-only typed aggregate. TEXT goes
    // through MinMax's scalar comparison, so "99999" sorts after "100000".
    measure(
        runner,
        "text_extrema",
        "min(value::text), max(value::text), count(*)",
        "",
        288 * MIB,
        || {
            vec![vec![
                Value::String("1".into()),
                Value::String("99999".into()),
                Value::Int64(100_000),
            ]]
        },
    );
}
