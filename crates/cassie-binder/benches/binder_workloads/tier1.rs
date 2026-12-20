use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_binder::aliases::{ordered_fields, qualifier};
use cassie_binder::conditional::{common_case_type, result_type};
use cassie_binder::{check_comparison, definition_guard};

use super::alias_fixtures::{self, LookupFixture, OrderedFieldsFixture};
use super::{definition_fixtures, type_fixtures};

const OWNER: &str = "tier1_hotpath_binder";
const ROUNDS: usize = 64;
const VARIANTS: usize = 4;
const OPERATIONS: u64 = 256;

pub fn run(runner: &mut CassieStressRunner) {
    aliases(runner);
    alias_metadata(runner);
    types(runner);
    definitions(runner);
}

fn aliases(runner: &mut CassieStressRunner) {
    for scale in alias_fixtures::LOOKUP_SCALES {
        let case = kernel("binder_alias", scale, OperationUnit::Lookup);
        if runner.is_enabled(&case) {
            let started = Instant::now();
            let fixture = LookupFixture::new(scale);
            fixture.should_resolve_only_the_expected_namespace();
            measure(runner, case, started, |index| {
                let (name, single) = black_box(fixture.input(index));
                u64::from(black_box(fixture.resolve(name, single)).is_ok())
            });
        }
    }
}

fn alias_metadata(runner: &mut CassieStressRunner) {
    let case = kernel("binder_alias_metadata", "qualifier", OperationUnit::Key);
    if runner.is_enabled(&case) {
        let started = Instant::now();
        alias_fixtures::should_encode_canonical_qualifiers();
        measure(runner, case, started, |index| {
            let output = black_box(qualifier(black_box(alias_fixtures::QUALIFIERS[index].0)));
            u64::from(!output.is_empty())
        });
    }
    for (scale, overflows) in [("positional-fields", false), ("positional-overflow", true)] {
        let mut case = kernel("binder_alias_metadata", scale, OperationUnit::Operation);
        if runner.is_enabled(&case) {
            let started = Instant::now();
            let fixtures = [0, 1, 2, 3].map(|index| OrderedFieldsFixture::new(overflows, index));
            for fixture in &fixtures {
                fixture.should_preserve_source_order_and_physical_spelling();
            }
            if overflows {
                case = case
                    .metadata("validated_micro", "true")
                    .metadata("micro_validation", "varied_inputs_accumulated_output");
            }
            measure(runner, case, started, |index| {
                let fixture = black_box(&fixtures[index]);
                let result = black_box(ordered_fields(
                    fixture.fields.into_iter(),
                    black_box(&fixture.aliases),
                ));
                result.map_or(0, |fields| {
                    u64::try_from(fields.len()).expect("field count fits")
                })
            });
        }
    }
}

fn types(runner: &mut CassieStressRunner) {
    for (scale, characters_and_arrays) in
        [("numeric-and-null", false), ("character-and-array", true)]
    {
        let case = kernel("binder_type", scale, OperationUnit::Operation);
        if runner.is_enabled(&case) {
            let started = Instant::now();
            let cases = type_fixtures::common_cases(characters_and_arrays);
            type_fixtures::should_select_exact_common_types(&cases);
            measure(runner, case, started, |index| {
                let (left, right, _) = black_box(&cases[index]);
                u64::from(black_box(common_case_type(left.clone(), right.clone())).is_some())
            });
        }
    }
    for (scale, rejects) in [("conditional-results", false), ("conditional-errors", true)] {
        let case = kernel("binder_type", scale, OperationUnit::Operation);
        if runner.is_enabled(&case) {
            let started = Instant::now();
            let cases = type_fixtures::conditional_cases(rejects);
            type_fixtures::should_resolve_or_reject_conditional_inputs(&cases);
            measure(runner, case, started, |index| {
                let (name, arguments, _) = black_box(&cases[index]);
                u64::from(black_box(result_type(name, arguments)).is_ok())
            });
        }
    }
}

fn definitions(runner: &mut CassieStressRunner) {
    for (scale, refuses) in [("parsed-admit", false), ("parsed-refuse", true)] {
        let case = kernel("binder_definition", scale, OperationUnit::Operation);
        if runner.is_enabled(&case) {
            let started = Instant::now();
            let cases = definition_fixtures::parsed_cases(refuses);
            definition_fixtures::should_admit_only_supported_parsed_expressions(&cases);
            measure(runner, case, started, |index| {
                let (expression, _) = black_box(&cases[index]);
                u64::from(black_box(definition_guard::expression(expression)).is_ok())
            });
        }
    }
    let case = kernel(
        "binder_definition",
        "check-compare",
        OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let started = Instant::now();
        let cases = definition_fixtures::check_cases();
        definition_fixtures::should_admit_only_the_recorded_check_field_operator_and_literal(
            &cases,
        );
        measure(runner, case, started, |index| {
            let (check, _) = black_box(&cases[index]);
            u64::from(black_box(check_comparison::validate(check)).is_ok())
        });
    }
}

fn kernel(workload: &str, scale: &str, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Kernel,
            0,
            format!("{OWNER}/{workload}/{scale}"),
        ),
        unit,
    )
}

fn measure(
    runner: &mut CassieStressRunner,
    case: StressCase,
    started: Instant,
    mut operation: impl FnMut(usize) -> u64,
) {
    let case = case
        .parameter("input_variants", VARIANTS.to_string())
        .metadata(
            "setup_time_ns",
            started.elapsed().as_nanos().max(1).to_string(),
        );
    runner.measure_micro_batch(case, OPERATIONS, || {
        let produced = (0..ROUNDS * VARIANTS)
            .map(|index| operation(index % VARIANTS))
            .sum::<u64>();
        black_box(produced)
    });
}
