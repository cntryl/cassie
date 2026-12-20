use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    BenchmarkObservation, CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_planner::logical;
use cassie_planner::physical::{self, partial_index};
use cassie_planner::{used, SelectParts};

mod oracles;

pub(crate) fn run(runner: &mut CassieStressRunner) {
    ctes(runner);
    bounds(runner);
    scalar_shapes(runner);
    partial_predicates(runner);
    adaptive_selection(runner);
}

fn kernel_case(workload: &str, scale: &str, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Kernel,
            0,
            format!("tier1_hotpath_planner/{scale}"),
        ),
        unit,
    )
}

fn setup(case: StressCase, started: Instant) -> StressCase {
    case.metadata(
        "setup_time_ns",
        started.elapsed().as_nanos().max(1).to_string(),
    )
}

struct MaskObservation {
    outcomes: u64,
    peak: u64,
}

impl BenchmarkObservation for MaskObservation {
    fn cardinality(&self) -> u64 {
        self.outcomes
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        Some(self.peak)
    }
}

fn ctes(runner: &mut CassieStressRunner) {
    for scale in oracles::CTE_SCALES {
        let case = kernel_case("planner_cte_liveness", scale, OperationUnit::Plan);
        if !runner.is_enabled(&case) {
            continue;
        }
        let start = Instant::now();
        let fixture = oracles::cte_fixture(scale);
        oracles::should_match_live_ctes_and_release_request_memory(&fixture);
        let reference_live = fixture.expected.iter().filter(|live| **live).count();
        let expected_live = if fixture.rejected { 0 } else { reference_live };
        let case = case
            .parameter("input_ctes", fixture.expected.len().to_string())
            .parameter("expected_live_ctes", expected_live.to_string());
        let controls = oracles::cte_controls(fixture.budget);
        let parts = SelectParts::of(&fixture.select);
        let operations = if scale == "transitive-48" { 32 } else { 128 };
        runner.measure_micro_batch(setup(case, start), operations, || {
            for _ in 0..operations {
                drop(black_box(used(black_box(&parts), &controls)));
            }
            MaskObservation {
                outcomes: operations,
                peak: u64::try_from(controls.peak_query_memory_bytes())
                    .expect("CTE memory fits the artifact"),
            }
        });
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

fn bounds(runner: &mut CassieStressRunner) {
    let constant = kernel_case("planner_bound", "constant", OperationUnit::Predicate);
    if runner.is_enabled(&constant) {
        let start = Instant::now();
        let inputs = oracles::bound_cases();
        oracles::should_check_literal_answers(&inputs, |bound| {
            logical::constant_bound(bound.as_ref())
        });
        let operations = 2_048;
        runner.measure_micro_batch(
            setup(constant, start)
                .parameter("input_variants", inputs.len().to_string())
                .metadata("validated_micro", "true")
                .metadata("micro_validation", "varied_inputs_accumulated_output"),
            operations,
            || {
                let mut checksum = 0_u64;
                for _ in 0..operations / 8 {
                    for (input, _) in &inputs {
                        let value = logical::constant_bound(black_box(input.as_ref()));
                        checksum = checksum.wrapping_add(value.map_or(0, |value| {
                            u64::try_from(value).expect("constant bound is non-negative") + 1
                        }));
                    }
                }
                black_box(checksum);
                operations
            },
        );
    }
    let admission = kernel_case("planner_bound", "shape-admission", OperationUnit::Predicate);
    if runner.is_enabled(&admission) {
        let start = Instant::now();
        let inputs = oracles::admission_cases();
        oracles::should_check_literal_answers(&inputs, logical::is_admitted);
        let operations = 256;
        runner.measure_micro_batch(
            setup(admission, start).parameter("input_variants", inputs.len().to_string()),
            operations,
            || {
                let mut accepted = 0_u64;
                for _ in 0..operations / 8 {
                    for (expr, _) in &inputs {
                        accepted += u64::from(logical::is_admitted(black_box(expr)));
                    }
                }
                black_box(accepted);
                operations
            },
        );
    }
}

fn scalar_shapes(runner: &mut CassieStressRunner) {
    for scale in oracles::SCALAR_SCALES {
        let case = kernel_case("planner_scalar_shape", scale, OperationUnit::Plan);
        if !runner.is_enabled(&case) {
            continue;
        }
        let start = Instant::now();
        let fixture = oracles::scalar_fixture(scale);
        oracles::should_prove_each_scalar_access_shape(&fixture);
        measure_outcomes(runner, setup(case, start), 128, || {
            let _ = black_box(physical::scalar_index_plan_shape(
                black_box(&fixture.plan),
                &fixture.index,
                &fixture.not_null,
            ));
        });
    }
}

fn partial_predicates(runner: &mut CassieStressRunner) {
    for (scale, matched) in [("matched-conjunct", true), ("disjunction", false)] {
        let case = kernel_case("planner_partial_predicate", scale, OperationUnit::Predicate);
        if !runner.is_enabled(&case) {
            continue;
        }
        let start = Instant::now();
        let (plan, index, residual) = oracles::partial_fixture(matched);
        oracles::should_discharge_only_an_exact_conjunct(&plan, &index, &residual, matched);
        measure_outcomes(runner, setup(case, start), 128, || {
            drop(black_box(partial_index::access_plan(
                black_box(&plan),
                &index,
            )));
        });
    }
}

fn adaptive_selection(runner: &mut CassieStressRunner) {
    for (scale, allowed) in [("guard-pass", true), ("confidence-refusal", false)] {
        let case = kernel_case("planner_adaptive_choice", scale, OperationUnit::Plan);
        if !runner.is_enabled(&case) {
            continue;
        }
        let start = Instant::now();
        let (selection, feedback, limits) = oracles::adaptive_fixture(allowed);
        oracles::should_switch_only_when_feedback_meets_the_guard(
            &selection, &feedback, limits, allowed,
        );
        let proposal = Some("by_key".to_owned());
        measure_outcomes(runner, setup(case, start), 128, || {
            drop(black_box(physical::select_adaptive_read_operator(
                black_box(&selection),
                proposal.clone(),
                &feedback,
                limits,
            )));
        });
    }
}

fn measure_outcomes(
    runner: &mut CassieStressRunner,
    case: StressCase,
    operations: u64,
    mut action: impl FnMut(),
) {
    runner.measure_micro_batch(case, operations, || {
        for _ in 0..operations {
            action();
        }
        operations
    });
}
