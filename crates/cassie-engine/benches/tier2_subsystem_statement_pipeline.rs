//! Fixed cost of the statement pipeline: each comparison statement runs warm,
//! end to end through `Cassie::execute_sql`, against empty application tables.
//! Row work is zero, so a sample measures what every read pays before and
//! after its rows: parse, cache lookups, binding, planning, feedback and result.

use std::hint::black_box;

use cassie_bench_support::application_statements::{SCHEMA, STATEMENTS};
use cassie_bench_support::{performance_benchmarks, stress};
use cassie_engine::app::Cassie;
use cassie_engine::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};

const STATEMENTS_PER_SAMPLE: usize = 64;
const WARM_RUNS: usize = 4;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_statement_pipeline",
    );
    let cases = STATEMENTS.map(|(name, _)| declared_case(name));
    if !cases.iter().any(|case| runner.is_enabled(case)) {
        runner.finish();
        return;
    }
    let mut config = CassieRuntimeConfig::default();
    // Never reuse rows: the result cache would skip the pipeline under test.
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("open memory database");
    cassie.startup().expect("start memory database");
    let session = cassie.create_session("root", None);
    for ddl in SCHEMA {
        cassie
            .execute_sql(&session, ddl, Vec::new())
            .unwrap_or_else(|_| panic!("create application schema: {ddl}"));
    }
    for (case, (name, sql)) in cases.into_iter().zip(STATEMENTS) {
        if !runner.is_enabled(&case) {
            continue;
        }
        for _ in 0..WARM_RUNS {
            cassie
                .execute_sql(&session, sql, Vec::new())
                .unwrap_or_else(|_| panic!("warm statement {name}"));
        }
        let metrics = cassie.clone();
        let case = case.runtime_evidence(move || metrics.metrics());
        runner.measure_counted_batch(case, STATEMENTS_PER_SAMPLE, || {
            let result = cassie
                .execute_sql(&session, black_box(sql), Vec::new())
                .unwrap_or_else(|_| panic!("statement {name}"));
            black_box(result);
            1
        });
    }
    runner.finish();
}

fn declared_case(name: &str) -> stress::StressCase {
    stress::StressCase::new("statement_pipeline_empty", name).runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            0,
            "tier2_subsystem_statement_pipeline/empty_application_schema",
        ),
        stress::OperationUnit::Statement,
    )
}
