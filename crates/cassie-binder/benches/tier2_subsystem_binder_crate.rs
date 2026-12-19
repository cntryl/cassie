use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_binder::parser::parse_statement;

const STATEMENTS: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_binder_crate",
    );
    let case = stress::StressCase::new("statement_parse_rebind", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            STATEMENTS,
            "tier2_subsystem_binder_crate/128",
        ),
        stress::OperationUnit::Statement,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let statements = (0..STATEMENTS)
            .map(|index| format!("SELECT {index} AS benchmark_value"))
            .collect::<Vec<_>>();
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                let mut parsed = Vec::with_capacity(STATEMENTS);
                for sql in &statements {
                    parsed.push(parse_statement(sql).expect("benchmark statement should parse"));
                }
                std::hint::black_box(parsed);
                u64::try_from(STATEMENTS).unwrap_or(0)
            },
        );
    }
    runner.finish();
}
