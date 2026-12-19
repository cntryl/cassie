use cassie_bench_support::{performance_benchmarks, stress};
use cassie_runtime::{error_class, CassieError};

const ERRORS_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_runtime",
    );
    let case = stress::StressCase::new("error_classification", "micro")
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
        runner.measure_micro_batch(case, ERRORS_PER_SAMPLE, || {
            let mut count = 0_u64;
            for index in 0..ERRORS_PER_SAMPLE {
                let error = if index % 2 == 0 {
                    CassieError::Execution(format!("benchmark execution error {index}"))
                } else {
                    CassieError::QueryCanceled
                };
                let class = error_class(std::hint::black_box(&error));
                std::hint::black_box(class);
                std::hint::black_box(&error);
                count = count.saturating_add(u64::from(!error_class(&error).is_empty()));
            }
            count
        });
    }
    runner.finish();
}
