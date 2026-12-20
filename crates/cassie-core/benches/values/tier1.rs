//! Isolated value kernels. Each invocation returns one result (including a
//! specified rejection). The oracle runs on that same kernel before timing.
use std::{hint::black_box, time::Instant};

use cassie_bench_support::{
    performance_benchmarks::FixtureClass,
    stress::{CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase},
};

#[path = "catalog.rs"]
mod catalog;
#[path = "containers.rs"]
mod containers;
#[path = "decimal.rs"]
mod decimal;
#[path = "extended.rs"]
mod extended;
#[path = "scalar.rs"]
mod scalar;
#[path = "temporal.rs"]
mod temporal;

const SHORT: u64 = 16_384;
const TYPICAL: u64 = 1_024;
const HEAVY: u64 = 128;

fn should_match_expected_result<I, R>(
    prepare: impl FnOnce() -> I,
    operation: &impl Fn(&I) -> R,
    verify: impl FnOnce(R),
) -> I {
    // Arrange
    let input = prepare();
    // Act
    let result = operation(&input);
    // Assert
    verify(result);
    input
}

fn kernel<I, R>(
    runner: &mut CassieStressRunner,
    workload: &str,
    count: u64,
    prepare: impl FnOnce() -> I,
    operation: impl Fn(&I) -> R,
    verify: impl FnOnce(R),
) {
    let case = StressCase::new(workload, "micro").runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Kernel,
            0,
            "tier1_hotpath_request_controls/micro",
        ),
        OperationUnit::Operation,
    );
    if !runner.is_enabled(&case) {
        return;
    }
    let start = Instant::now();
    let input = should_match_expected_result(prepare, &operation, verify);
    runner.measure_micro_batch(
        case.metadata(
            "setup_time_ns",
            start.elapsed().as_nanos().max(1).to_string(),
        )
        .metadata("validated_micro", "true"),
        count,
        || {
            for _ in 0..count {
                let _ = black_box(operation(black_box(&input)));
            }
            count
        },
    );
}

fn text<R>(
    runner: &mut CassieStressRunner,
    workload: &str,
    count: u64,
    input: &str,
    operation: impl Fn(&str) -> R,
    verify: impl FnOnce(R),
) {
    kernel(
        runner,
        workload,
        count,
        || input,
        |value| operation(value),
        verify,
    );
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    scalar::run(runner);
    decimal::run(runner);
    temporal::run(runner);
    extended::run(runner);
    containers::run(runner);
    catalog::run(runner);
}
