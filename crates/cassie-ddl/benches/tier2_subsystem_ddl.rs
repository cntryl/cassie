use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_ddl::constraint_lifecycle::plan_constraint_drop;
use cassie_sql::declarations::FieldConstraint;

const CONSTRAINTS: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_ddl",
    );
    let case = stress::StressCase::new("constraint_drop_plan", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            CONSTRAINTS,
            "tier2_subsystem_ddl/128",
        ),
        stress::OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let constraints = (0..CONSTRAINTS)
            .map(|index| {
                let mut field = FieldConstraint::<()>::new(format!("field_{index}"));
                field.unique = true;
                field.unique_name = Some(format!("bench_unique_{index}"));
                field
            })
            .collect::<Vec<_>>();
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                let mut planned = 0_u64;
                for index in 0..CONSTRAINTS {
                    let name = format!("bench_unique_{index}");
                    let plan =
                        plan_constraint_drop("bench_table", constraints.clone(), &name, false)
                            .expect("constraint drop plan should succeed")
                            .expect("named constraint should exist");
                    planned = planned.saturating_add(
                        u64::try_from(plan.remaining_constraints.len()).unwrap_or(0),
                    );
                }
                std::hint::black_box(planned);
                u64::try_from(CONSTRAINTS).unwrap_or(0)
            },
        );
    }
    runner.finish();
}
