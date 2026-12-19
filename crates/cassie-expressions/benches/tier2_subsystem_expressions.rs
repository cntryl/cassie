use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_expressions::like::like_matches;

const MATCHES: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_expressions",
    );
    let case = stress::StressCase::new("like_match_batch", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            MATCHES,
            "tier2_subsystem_expressions/128",
        ),
        stress::OperationUnit::Comparison,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let values = (0..MATCHES)
            .map(|index| format!("projection-row-{index}"))
            .collect::<Vec<_>>();
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                let mut match_count = 0_u64;
                for value in &values {
                    match_count = match_count.saturating_add(u64::from(
                        like_matches(value, "projection-%").expect("pattern should match"),
                    ));
                }
                std::hint::black_box(match_count);
                u64::try_from(MATCHES).unwrap_or(0)
            },
        );
    }
    runner.finish();
}
