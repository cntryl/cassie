//! Public SQL kernels. Fixtures, parsing of reusable paths and semantic
//! preflights stay outside each measured batch.

use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::{
    performance_benchmarks::FixtureClass,
    stress::{CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase},
};

mod expressions;
mod identifiers;
mod lexical;

fn should_match_the_expected_kernel_output<T>(work: &impl Fn() -> T, oracle: impl FnOnce(T)) {
    // Arrange
    let operation = work;
    // Act
    let actual = operation();
    // Assert
    oracle(actual);
}

struct Sample {
    case: StressCase,
    started: Instant,
}

impl Sample {
    fn enabled(runner: &CassieStressRunner, name: &str, unit: OperationUnit) -> Option<Self> {
        let case = StressCase::new(name, "micro")
            .metadata("validated_micro", "true")
            .runtime_contract(
                FixtureDeclaration::new(FixtureClass::Kernel, 0, "tier1_hotpath_sql/micro"),
                unit,
            );
        runner.is_enabled(&case).then(|| Self {
            case,
            started: Instant::now(),
        })
    }

    fn measure<T>(
        self,
        runner: &mut CassieStressRunner,
        count: u64,
        work: impl Fn() -> T,
        oracle: impl FnOnce(T),
    ) {
        should_match_the_expected_kernel_output(&work, oracle);
        let case = self.case.metadata(
            "setup_time_ns",
            self.started.elapsed().as_nanos().max(1).to_string(),
        );
        runner.measure_micro_batch(case, count, || {
            for _ in 0..count {
                let _ = black_box(work());
            }
            count
        });
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    identifiers::run(runner);
    lexical::run(runner);
    expressions::run(runner);
}
