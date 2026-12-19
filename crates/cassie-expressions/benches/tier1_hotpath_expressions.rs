use cassie_bench_support::{performance_benchmarks, stress};
use cassie_expressions::like::like_matches;

const PATTERN: &str = r"projection\_%";
const MATCHES_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_expressions",
    );
    let case = stress::StressCase::new("like_prebuilt_escape", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_expressions/like",
        ),
        stress::OperationUnit::Comparison,
    );
    if runner.is_enabled(&case) {
        should_match_only_escaped_literal_separators();
        let inputs = (0..MATCHES_PER_SAMPLE)
            .map(|index| {
                let separator = if index % 2 == 0 { '_' } else { '-' };
                format!("projection{separator}row-{index}")
            })
            .collect::<Vec<_>>();
        runner.measure_micro_batch(case, MATCHES_PER_SAMPLE, || {
            let mut matches = 0;
            for value in &inputs {
                matches += u64::from(like_matches(value, PATTERN).expect("valid LIKE"));
            }
            matches
        });
    }
    runner.finish();
}

fn should_match_only_escaped_literal_separators() {
    // Arrange
    let values = [
        "projection_row-2",
        "projectionXrow-1",
        "project_row-2",
        "projection_é",
    ];
    // Act
    let matched = values.map(|value| like_matches(value, PATTERN).expect("valid LIKE"));
    // Assert
    assert_eq!(matched, [true, false, false, true]);
}
