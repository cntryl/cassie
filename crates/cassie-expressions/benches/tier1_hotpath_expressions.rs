use cassie_bench_support::{performance_benchmarks, stress};
use cassie_expressions::like::like_matches;

const MATCHES_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_expressions",
    );
    let case = stress::StressCase::new("like_match", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_expressions/like",
        ),
        stress::OperationUnit::Comparison,
    );
    if runner.is_enabled(&case) {
        runner.measure_micro_batch(case, MATCHES_PER_SAMPLE, || {
            let mut match_count = 0_u64;
            for index in 0..MATCHES_PER_SAMPLE {
                let value = format!("projection-row-{index}");
                let did_match = like_matches(&value, "projection-%").expect("pattern should match");
                std::hint::black_box(&value);
                match_count = match_count.saturating_add(u64::from(did_match));
            }
            match_count
        });
    }
    runner.finish();
}
