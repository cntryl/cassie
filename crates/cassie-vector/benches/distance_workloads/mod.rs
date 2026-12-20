use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};

mod coordinates;
mod index_metadata;
mod metrics;

const VARIANT_COUNT: usize = 8;

pub(super) fn run(runner: &mut CassieStressRunner) {
    metrics::run(runner);
    coordinates::run(runner);
    index_metadata::run(runner);
}

fn kernel(workload: impl Into<String>, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, "micro").runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Kernel,
            0,
            "tier1_hotpath_vector_distance/micro",
        ),
        unit,
    )
}

fn measure<I, O>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    operations: u64,
    setup: impl FnOnce() -> I,
    operation: impl Fn(&I) -> O,
    check: impl FnOnce(&I, O),
) {
    if !runner.is_enabled(&case) {
        return;
    }

    let setup_started = Instant::now();
    let input = setup();
    should_match_the_independent_kernel_oracle(&input, &operation, check);
    let case = case.metadata(
        "setup_time_ns",
        setup_started.elapsed().as_nanos().max(1).to_string(),
    );
    runner.measure_micro_batch(case, operations, || {
        for _ in 0..operations {
            black_box(operation(black_box(&input)));
        }
        operations
    });
}

fn measure_varied<I, O>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    rounds: u64,
    setup: impl FnOnce() -> [I; VARIANT_COUNT],
    operation: impl Fn(&I) -> O,
    check: impl Fn(&I, O),
    observe: impl Fn(O) -> u64,
) {
    if !runner.is_enabled(&case) {
        return;
    }

    let setup_started = Instant::now();
    let inputs = setup();
    for input in &inputs {
        should_match_the_independent_kernel_oracle(input, &operation, &check);
    }
    let case = case
        .metadata(
            "setup_time_ns",
            setup_started.elapsed().as_nanos().max(1).to_string(),
        )
        .metadata("validated_micro", "true")
        .metadata("micro_validation", "varied_inputs_accumulated_output")
        .parameter("input_variants", VARIANT_COUNT.to_string());
    let operations = rounds * u64::try_from(inputs.len()).expect("variant count fits u64");
    runner.measure_micro_batch(case, operations, || {
        let mut accumulated = 0_u64;
        // Keep each input opaque and incorporate every result, including errors.
        for _ in 0..rounds {
            for input in &inputs {
                let result = operation(black_box(input));
                accumulated = accumulated.wrapping_add(observe(result));
            }
        }
        black_box(accumulated);
        operations
    });
}

fn should_match_the_independent_kernel_oracle<I, O>(
    input: &I,
    operation: &impl Fn(&I) -> O,
    check: impl FnOnce(&I, O),
) {
    // Arrange
    let run = operation;
    // Act
    let result = run(input);
    // Assert
    check(input, result);
}
