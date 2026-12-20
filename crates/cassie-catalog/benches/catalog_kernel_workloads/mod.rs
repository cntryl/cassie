use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};

mod builtin;
mod metadata;
mod objects;
mod scope;

const VARIANTS: usize = 8;

pub(super) fn run(runner: &mut CassieStressRunner) {
    scope::run(runner);
    objects::run(runner);
    builtin::run(runner);
    metadata::run(runner);
}

fn kernel(workload: &str, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, "micro").runtime_contract(
        FixtureDeclaration::new(FixtureClass::Kernel, 0, "tier1_hotpath_catalog/search_path"),
        unit,
    )
}

fn lookup(workload: &str) -> StressCase {
    kernel(workload, OperationUnit::Lookup)
}

fn operation(workload: &str) -> StressCase {
    kernel(workload, OperationUnit::Operation)
}

fn measure<I, V, O>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    rounds: u64,
    setup: impl FnOnce() -> (I, [V; VARIANTS]),
    action: impl Fn(&I, &V) -> O,
    check: impl Fn(&I, &V, O),
    observe: impl Fn(O) -> u64,
) {
    measure_checked(
        runner,
        case,
        rounds,
        setup,
        |input, variant| check(input, variant, action(input, variant)),
        |input, variant| observe(action(input, variant)),
    );
}

fn measure_checked<I, V>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    rounds: u64,
    setup: impl FnOnce() -> (I, [V; VARIANTS]),
    check: impl Fn(&I, &V),
    observe: impl Fn(&I, &V) -> u64,
) {
    if !runner.is_enabled(&case) {
        return;
    }

    let started = Instant::now();
    let (input, variants) = setup();
    for variant in &variants {
        check(&input, variant);
    }
    measure_observed(runner, case, rounds, started, &input, &variants, observe);
}

fn measure_observed<I, V>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    rounds: u64,
    started: Instant,
    input: &I,
    variants: &[V; VARIANTS],
    observe: impl Fn(&I, &V) -> u64,
) {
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
            for variant in variants {
                accumulated =
                    accumulated.wrapping_add(observe(black_box(input), black_box(variant)));
            }
        }
        black_box(accumulated);
        operations
    });
}

fn text_evidence(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let length = u64::try_from(bytes.len()).expect("fixture text length fits u64");
    length
        + u64::from(bytes.first().copied().unwrap_or_default())
        + u64::from(bytes.last().copied().unwrap_or_default())
}

fn optional_oid(oid: Option<u32>) -> u64 {
    oid.map_or(1, u64::from)
}
