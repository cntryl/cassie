use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_runtime::{error_class, CassieError};

const ERRORS: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_runtime",
    );
    let case = stress::StressCase::new("error_classification_batch", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            ERRORS,
            "tier2_subsystem_runtime/128",
        ),
        stress::OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let errors = (0..ERRORS)
            .map(|index| {
                if index % 2 == 0 {
                    CassieError::Execution(format!("error-{index}"))
                } else {
                    CassieError::ResourceLimit(format!("limit-{index}"))
                }
            })
            .collect::<Vec<_>>();
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                let mut count = 0_u64;
                for error in &errors {
                    count = count.saturating_add(u64::from(!error_class(error).is_empty()));
                }
                std::hint::black_box(count);
                u64::try_from(ERRORS).unwrap_or(0)
            },
        );
    }
    runner.finish();
}
