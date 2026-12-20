use cassie_bench_support::{performance_benchmarks, stress};
use cassie_runtime::{error_class, CassieError};

#[path = "json/tier1.rs"]
mod json;
#[path = "lifecycle/tier1.rs"]
mod lifecycle;

const ERRORS_PER_SAMPLE: u64 = 65_536;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_runtime",
    );
    let case = stress::StressCase::new("classify_prebuilt_error", "micro")
        .metadata("validated_micro", "true")
        .runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Kernel,
                0,
                "tier1_hotpath_runtime/error_class",
            ),
            stress::OperationUnit::Operation,
        );
    if runner.is_enabled(&case) {
        let errors = [
            CassieError::Execution("invalid value".into()),
            CassieError::QueryCanceled,
        ];
        should_distinguish_error_classes(&errors);
        runner.measure_micro_batch(case, ERRORS_PER_SAMPLE, || {
            for error in errors
                .iter()
                .cycle()
                .take(usize::try_from(ERRORS_PER_SAMPLE).expect("batch fits usize"))
            {
                std::hint::black_box(error_class(std::hint::black_box(error)));
            }
            ERRORS_PER_SAMPLE
        });
    }
    lifecycle::run(&mut runner);
    json::run(&mut runner);
    runner.finish();
}

fn should_distinguish_error_classes(errors: &[CassieError; 2]) {
    // Arrange
    let expected = ["execution", "query_canceled"];
    // Act
    let actual = errors.each_ref().map(error_class);
    // Assert
    assert_eq!(actual, expected);
}
