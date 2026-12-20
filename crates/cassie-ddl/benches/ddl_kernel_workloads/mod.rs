use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};

mod constraints;
mod names;
mod text;

const VARIANTS: usize = 8;

pub(super) fn run(runner: &mut CassieStressRunner) {
    constraints::run(runner);
    text::run(runner);
    names::run(runner);
}

fn kernel(workload: &str) -> StressCase {
    StressCase::new(workload, "micro").runtime_contract(
        FixtureDeclaration::new(FixtureClass::Kernel, 0, "tier1_hotpath_ddl/composite_name"),
        OperationUnit::Operation,
    )
}

fn measure<I, O>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    rounds: u64,
    setup: impl FnOnce() -> [I; VARIANTS],
    action: impl Fn(&I) -> O,
    check: impl Fn(&I, O),
    observe: impl Fn(O) -> u64,
) {
    measure_mut(
        runner,
        case,
        rounds,
        setup,
        |input| check(input, action(input)),
        |input| observe(action(input)),
    );
}

fn measure_mut<I>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    rounds: u64,
    setup: impl FnOnce() -> [I; VARIANTS],
    check: impl Fn(&I),
    run: impl Fn(&mut I) -> u64,
) {
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let mut inputs = setup();
    for input in &inputs {
        check(input);
    }
    let case = case
        .metadata(
            "setup_time_ns",
            started.elapsed().as_nanos().max(1).to_string(),
        )
        .metadata("validated_micro", "true")
        .metadata("micro_validation", "varied_inputs_accumulated_output")
        .parameter("input_variants", VARIANTS.to_string());
    let operations = rounds * u64::try_from(VARIANTS).expect("variant count fits u64");
    runner.measure_micro_batch(case, operations, || {
        let mut accumulated = 0_u64;
        for _ in 0..rounds {
            for input in &mut inputs {
                accumulated = accumulated.wrapping_add(run(black_box(input)));
            }
        }
        black_box(accumulated);
        operations
    });
}

fn text_evidence(text: &str) -> u64 {
    let bytes = text.as_bytes();
    u64::try_from(bytes.len()).expect("fixture text length fits u64")
        + u64::from(bytes.first().copied().unwrap_or_default())
        + u64::from(bytes.last().copied().unwrap_or_default())
}

fn optional_text_evidence(text: Option<&str>) -> u64 {
    text.map_or(1, text_evidence)
}
