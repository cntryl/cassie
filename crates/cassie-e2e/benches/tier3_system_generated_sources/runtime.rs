//! Exercise native result rendering and query-controlled JSONB conversion.
use std::time::Instant;

use cassie::types::Value;
use cassie_bench_support::stress::CassieStressRunner;
use cassie_runtime::controls::QueryCancellationHandle;

use super::request_memory::{check_retired, open, should_materialize_expected_rows, Observation};

const BUDGET: usize = 64 * 1024 * 1024;

fn numeric_rows() -> Vec<Vec<Value>> {
    (1..=1024)
        .map(|amount| vec![Value::String(format!("{amount}.00"))])
        .collect()
}

fn jsonb_rows() -> Vec<Vec<Value>> {
    // The last duplicate wins. JSONB orders keys by length, then by bytes.
    (1_i64..=128)
        .map(|value| {
            vec![
                Value::Int64(value),
                Value::String(format!(r#"{{"k": {value}, "items": [true, null]}}"#)),
            ]
        })
        .collect()
}

fn measure(
    runner: &mut CassieStressRunner,
    workload: &str,
    sql: &str,
    column_oids: &[i64],
    expected_rows: fn() -> Vec<Vec<Value>>,
) {
    let case = super::generated_case(workload);
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let cassie = open(BUDGET, BUDGET);
    let session = cassie.create_session("benchmark", None);
    let expected = expected_rows();
    let path = should_materialize_expected_rows(&cassie, &session, sql, &expected, BUDGET);
    let shared_peak = cassie
        .runtime()
        .snapshot()
        .query
        .shared_peak_accounted_memory_bytes;
    let metrics = cassie.clone();

    runner.measure_batch(
        case.parameter("shared_budget_bytes", BUDGET.to_string())
            .parameter("query_budget_bytes", BUDGET.to_string())
            .metadata("preflight_shared_peak_bytes", shared_peak.to_string())
            .metadata("setup_time_ns", started.elapsed().as_nanos().to_string())
            .preflight_evidence(path.selected_access_path(), path.fallback_reason())
            .runtime_evidence(move || metrics.metrics()),
        1,
        || {
            cassie
                .execute_sql_with_cancellation_converted(
                    &session,
                    sql,
                    vec![],
                    &QueryCancellationHandle::new(),
                    |result, controls| {
                        assert!(result
                            .columns()
                            .iter()
                            .map(|column| column.type_oid)
                            .eq(column_oids.iter().copied()));
                        assert_eq!(result.rows(), expected);
                        let peak = controls.peak_query_memory_bytes();
                        assert!((1..=BUDGET).contains(&peak));
                        Ok(Observation {
                            rows: u64::try_from(result.row_count()).expect("row count"),
                            peak_bytes: u64::try_from(peak).expect("peak bytes"),
                        })
                    },
                )
                .expect("generated projection")
        },
    );
    check_retired(&cassie, BUDGET);
    assert_eq!(
        cassie.runtime().snapshot().execution_result_cache.entries,
        0
    );
    cassie.shutdown();
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    // Preserve the native NUMERIC carrier all the way to QueryResultBuilder.
    measure(
        runner,
        "runtime_numeric_projection",
        "SELECT amount FROM generate_series(1.00::numeric,100000.00::numeric,1.00::numeric) s(amount) LIMIT 1024",
        &[1700],
        numeric_rows,
    );
    measure(
        runner,
        "runtime_jsonb_projection",
        r#"SELECT value, ('{"items":[true,null],"k":0,"k":' || value::text || '}')::jsonb AS doc FROM generate_series(1,100000) s(value) LIMIT 128"#,
        &[23, 3802],
        jsonb_rows,
    );
}
