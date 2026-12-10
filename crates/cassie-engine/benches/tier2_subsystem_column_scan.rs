#[path = "support/context.rs"]
mod context;
#[path = "support/column_codec_context.rs"]
mod workloads;

use cassie_bench_support::{performance_benchmarks, stress};

const ROWS: usize = 2_048;
const FIXTURE_ID: &str = "tier2_subsystem_column_scan/2k";
const COMPRESSIBLE_CANDIDATE: &str = "perf.column.selective_encoded_scan.2k";
const COMPRESSIBLE_BASELINE: &str = "perf.column.selective_plain_scan_baseline.2k";
const INCOMPRESSIBLE_CANDIDATE: &str = "perf.column.incompressible_adaptive_scan.2k";
const INCOMPRESSIBLE_BASELINE: &str = "perf.column.incompressible_plain_scan_baseline.2k";
const ALP_CANDIDATE: &str = "perf.column.alp_selective_scan.2k";
const ALP_BASELINE: &str = "perf.column.alp_plain_scan_baseline.2k";
const FSST_CANDIDATE: &str = "perf.column.fsst_selective_scan.2k";
const FSST_BASELINE: &str = "perf.column.fsst_plain_scan_baseline.2k";

/// Queries executed in each slower compressible column-codec acceptance sample.
const COMPRESSIBLE_COLUMN_CODEC_QUERIES_PER_SAMPLE: usize = 256;

/// Queries executed in each fast column-codec acceptance sample.
///
/// These sub-millisecond query paths need a multi-second paired window so shared-runner
/// scheduling noise does not invalidate candidate and baseline together.
const FAST_COLUMN_CODEC_QUERIES_PER_SAMPLE: usize = 8_192;

/// Queries executed in each low-cardinality FSST acceptance sample.
const FSST_COLUMN_CODEC_QUERIES_PER_SAMPLE: usize = 512;

const INCOMPRESSIBLE_AUTO_SQL: &str =
    "SELECT title, body FROM bench_documents_incompressible WHERE title >= '000000000000079c-'";
const INCOMPRESSIBLE_PLAIN_SQL: &str =
    "SELECT title, body FROM bench_documents_incompressible_plain WHERE title >= '000000000000079c-'";
const ALP_AUTO_SQL: &str = "SELECT score FROM bench_documents_alp WHERE score >= 9.24";
const ALP_PLAIN_SQL: &str = "SELECT score FROM bench_documents_alp_plain WHERE score >= 9.24";
const FSST_AUTO_SQL: &str = "SELECT body FROM bench_documents_fsst WHERE score = 1";
const FSST_PLAIN_SQL: &str = "SELECT body FROM bench_documents_fsst_plain WHERE score = 1";

#[derive(Clone, Copy)]
struct Scenario {
    workload: &'static str,
    sql: &'static str,
    queries_per_sample: usize,
    expected_rows: usize,
}

const SCENARIOS: [Scenario; 8] = [
    Scenario {
        workload: "selective_encoded_scan",
        sql: workloads::COMPRESSIBLE_AUTO_SQL,
        queries_per_sample: COMPRESSIBLE_COLUMN_CODEC_QUERIES_PER_SAMPLE,
        expected_rows: 100,
    },
    Scenario {
        workload: "selective_plain_scan_baseline",
        sql: workloads::COMPRESSIBLE_PLAIN_SQL,
        queries_per_sample: COMPRESSIBLE_COLUMN_CODEC_QUERIES_PER_SAMPLE,
        expected_rows: 100,
    },
    Scenario {
        workload: "incompressible_adaptive_scan",
        sql: INCOMPRESSIBLE_AUTO_SQL,
        queries_per_sample: FAST_COLUMN_CODEC_QUERIES_PER_SAMPLE,
        expected_rows: 100,
    },
    Scenario {
        workload: "incompressible_plain_scan_baseline",
        sql: INCOMPRESSIBLE_PLAIN_SQL,
        queries_per_sample: FAST_COLUMN_CODEC_QUERIES_PER_SAMPLE,
        expected_rows: 100,
    },
    Scenario {
        workload: "alp_selective_scan",
        sql: ALP_AUTO_SQL,
        queries_per_sample: FAST_COLUMN_CODEC_QUERIES_PER_SAMPLE,
        expected_rows: 100,
    },
    Scenario {
        workload: "alp_plain_scan_baseline",
        sql: ALP_PLAIN_SQL,
        queries_per_sample: FAST_COLUMN_CODEC_QUERIES_PER_SAMPLE,
        expected_rows: 100,
    },
    Scenario {
        workload: "fsst_selective_scan",
        sql: FSST_AUTO_SQL,
        queries_per_sample: FSST_COLUMN_CODEC_QUERIES_PER_SAMPLE,
        expected_rows: 8,
    },
    Scenario {
        workload: "fsst_plain_scan_baseline",
        sql: FSST_PLAIN_SQL,
        queries_per_sample: FSST_COLUMN_CODEC_QUERIES_PER_SAMPLE,
        expected_rows: 8,
    },
];

fn require_relative_gates(runner: &mut stress::CassieStressRunner, selections: &[bool]) {
    if selections[0] && selections[1] {
        runner.require_relative_p95(COMPRESSIBLE_CANDIDATE, COMPRESSIBLE_BASELINE, 0.85);
    }
    if selections[2] && selections[3] {
        runner.require_relative_p95(INCOMPRESSIBLE_CANDIDATE, INCOMPRESSIBLE_BASELINE, 1.05);
    }
    if selections[4] && selections[5] {
        runner.require_relative_p95(ALP_CANDIDATE, ALP_BASELINE, 1.05);
    }
    if selections[6] && selections[7] {
        runner.require_relative_p95(FSST_CANDIDATE, FSST_BASELINE, 1.05);
    }
}

fn assert_column_measurement_metrics(before: &serde_json::Value, after: &serde_json::Value) {
    assert!(
        after["column_batches"]["scans"]
            .as_u64()
            .unwrap_or_default()
            > before["column_batches"]["scans"]
                .as_u64()
                .unwrap_or_default()
    );
    assert_eq!(
        after["column_batches"]["fallback_scans"]
            .as_u64()
            .unwrap_or_default(),
        before["column_batches"]["fallback_scans"]
            .as_u64()
            .unwrap_or_default()
    );
    assert_eq!(
        after["feedback"]["writes"].as_u64().unwrap_or_default(),
        before["feedback"]["writes"].as_u64().unwrap_or_default(),
        "Tier 2 column sampling must not persist operator feedback"
    );
}

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_column_scan",
    );
    let measurements = SCENARIOS
        .into_iter()
        .map(|scenario| {
            let case = case(scenario.workload);
            let selected = runner.is_enabled(&case);
            (scenario, case, selected)
        })
        .collect::<Vec<_>>();
    let selections = measurements
        .iter()
        .map(|(_, _, selected)| *selected)
        .collect::<Vec<_>>();
    if selections.iter().any(|selected| *selected) {
        let setup_started = std::time::Instant::now();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("benchmark runtime");
        let context = runtime
            .block_on(workloads::column_codec_acceptance_context(ROWS))
            .expect("prepare Tier 2 column codec acceptance fixture");
        let compiled_cases = measurements
            .into_iter()
            .map(|(scenario, case, _)| {
                let plan = context
                    .cassie
                    .compile_sql_physical_plan_for_diagnostics(scenario.sql)
                    .expect("compile Tier 2 column scan plan");
                (scenario, case, plan)
            })
            .collect::<Vec<_>>();
        let setup_time = setup_started.elapsed().as_nanos().max(1).to_string();
        let measured_cases = compiled_cases
            .into_iter()
            .map(|(scenario, case, plan)| {
                let case = case
                    .metadata("setup_time_ns", &setup_time)
                    .metadata("measurement_order", "balanced_alternating_pairs")
                    .parameter(
                        "queries_per_sample",
                        scenario.queries_per_sample.to_string(),
                    );
                (scenario, case, plan)
            })
            .collect::<Vec<_>>();
        let before = context.cassie.metrics();
        for pair in measured_cases.chunks(2) {
            let queries_per_sample = pair[0].0.queries_per_sample;
            assert!(
                pair.iter()
                    .all(|(scenario, _, _)| scenario.queries_per_sample == queries_per_sample),
                "candidate and baseline must use the same query count"
            );
            let cases = pair
                .iter()
                .map(|(_, case, _)| case.clone())
                .collect::<Vec<_>>();
            runner.measure_counted_interleaved(cases, queries_per_sample, |case_index, queries| {
                let scenario = pair[case_index].0;
                let plan = &pair[case_index].2;
                let mut completed_rows = 0usize;
                for _ in 0..queries {
                    let result = context
                        .cassie
                        .execute_physical_plan_for_diagnostics(&context.session, plan)
                        .expect("execute Tier 2 column scan");
                    assert_eq!(result.rows().len(), scenario.expected_rows);
                    completed_rows = completed_rows.saturating_add(result.rows().len());
                }
                u64::try_from(completed_rows).expect("result cardinality should fit u64")
            });
        }
        let after = context.cassie.metrics();
        assert_column_measurement_metrics(&before, &after);
        require_relative_gates(&mut runner, &selections);
    }
    runner.finish();
}

fn case(workload: &str) -> stress::StressCase {
    stress::StressCase::new(workload, "2k").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            ROWS,
            FIXTURE_ID,
        ),
        stress::OperationUnit::ResultRow,
    )
}
