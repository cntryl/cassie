use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_planner::{logical, optimizer};

mod oracles;

pub(crate) fn run(runner: &mut CassieStressRunner) {
    for (scale, relations, invocations) in oracles::JOIN_CASES {
        let case = plan_case("planner_join_enumeration", scale, relations);
        if !runner.is_enabled(&case) {
            continue;
        }
        let start = Instant::now();
        let fixture = oracles::join_fixture(scale, relations);
        oracles::should_preserve_the_exact_reordered_on_tree(&fixture);
        runner.measure_counted_batch(setup(case, start), invocations, || {
            drop(black_box(optimizer::optimize_inner_joins(
                black_box(fixture.source.clone()),
                &fixture.stats,
            )));
            1
        });
    }
    for (scale, projection_width, invocations) in oracles::LOGICAL_CASES {
        let case = plan_case("planner_logical_plan", scale, projection_width);
        if !runner.is_enabled(&case) {
            continue;
        }
        let start = Instant::now();
        let statement = oracles::logical_fixture(scale);
        oracles::should_plan_the_declared_shape(&statement, scale);
        runner.measure_counted_batch(setup(case, start), invocations, || {
            drop(black_box(
                logical::plan(black_box(&statement)).expect("valid logical input"),
            ));
            1
        });
    }
    for (scale, indexes, invocations) in oracles::PHYSICAL_CASES {
        // A physical workload contains one complete statement, with the
        // actual index inventory size exposed as its own dimension.
        let case = plan_case("planner_physical_plan", scale, 1)
            .parameter("index_inventory", indexes.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let start = Instant::now();
        let fixture = oracles::physical_fixture(scale, indexes);
        oracles::should_select_the_declared_path_and_estimates(&fixture, scale);
        runner.measure_counted_batch(setup(case, start), invocations, || {
            drop(black_box(oracles::plan_physical(black_box(&fixture))));
            1
        });
    }
}

fn plan_case(workload: &str, scale: &str, fixture_rows: usize) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Subsystem,
            fixture_rows,
            format!("tier2_subsystem_planner/{scale}"),
        ),
        OperationUnit::Plan,
    )
}

fn setup(case: StressCase, started: Instant) -> StressCase {
    case.parameter("operations_per_invocation", "1")
        .parameter("result_cardinality_per_invocation", "1")
        .metadata(
            "setup_time_ns",
            started.elapsed().as_nanos().max(1).to_string(),
        )
}
