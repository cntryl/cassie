use std::fmt::Debug;
use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit, StressCase};
use cassie_bench_support::{performance_benchmarks, stress};
use cassie_expressions::like::like_matches;

#[path = "expression_kernels/numeric.rs"]
mod numeric;
#[path = "expression_kernels/patterns.rs"]
mod patterns;
#[path = "expression_kernels/structured.rs"]
mod structured;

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
    numeric::run(&mut runner);
    patterns::run(&mut runner);
    structured::run(&mut runner);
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

pub(crate) fn kernel_case(workload: &str, scale: &str, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            format!("tier1_hotpath_expressions/{scale}"),
        ),
        unit,
    )
}

pub(crate) fn measure_kernel<I, O: PartialEq + Debug>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    rounds: u64,
    fixture: impl FnOnce() -> [(I, O); 8],
    action: impl Fn(&I) -> O,
) {
    measure_kernel_impl(runner, case, rounds, fixture, action, |output| {
        let _ = black_box(output);
        0
    });
}

pub(crate) fn measure_observed_kernel<I, O: PartialEq + Debug>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    rounds: u64,
    fixture: impl FnOnce() -> [(I, O); 8],
    action: impl Fn(&I) -> O,
    observe: impl Fn(O) -> u64,
) {
    measure_kernel_impl(
        runner,
        case.metadata("validated_micro", "true")
            .metadata("micro_validation", "varied_inputs_accumulated_output"),
        rounds,
        || {
            should_accumulate_each_timed_output_across_rounds();
            fixture()
        },
        action,
        observe,
    );
}

fn measure_kernel_impl<I, O: PartialEq + Debug>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    rounds: u64,
    fixture: impl FnOnce() -> [(I, O); 8],
    action: impl Fn(&I) -> O,
    observe: impl Fn(O) -> u64,
) {
    if !runner.is_enabled(&case) {
        return;
    }

    let setup = Instant::now();
    let inputs = fixture();
    should_match_prebuilt_expression_outputs(&inputs, &action);
    let operations = 8 * rounds;
    runner.measure_micro_batch(
        case.parameter("input_variants", "8").metadata(
            "setup_time_ns",
            setup.elapsed().as_nanos().max(1).to_string(),
        ),
        operations,
        || {
            black_box(accumulate_kernel_outputs(
                &inputs, rounds, &action, &observe,
            ));
            operations
        },
    );
}

fn accumulate_kernel_outputs<I, O>(
    inputs: &[(I, O); 8],
    rounds: u64,
    action: &impl Fn(&I) -> O,
    observe: &impl Fn(O) -> u64,
) -> u64 {
    let mut accumulated = 0_u64;
    for _ in 0..rounds {
        for (input, _) in inputs {
            accumulated = accumulated.wrapping_add(observe(action(black_box(input))));
        }
    }
    accumulated
}

fn should_match_prebuilt_expression_outputs<I, O: PartialEq + Debug>(
    inputs: &[(I, O); 8],
    action: &impl Fn(&I) -> O,
) {
    // Arrange
    for (index, (input, expected)) in inputs.iter().enumerate() {
        // Act
        let output = action(input);
        // Assert
        assert_eq!(&output, expected, "fixture {index}");
    }
}

fn should_accumulate_each_timed_output_across_rounds() {
    // Arrange
    let inputs = [
        (0, 0),
        (1, 0),
        (2, 0),
        (3, 0),
        (4, 0),
        (5, 0),
        (6, 0),
        (7, 0),
    ];

    // Act
    let observed = accumulate_kernel_outputs(&inputs, 2, &|input| *input, &|output| {
        u64::MAX.wrapping_add(output)
    });

    // Assert
    assert_eq!(observed, 40);
}
