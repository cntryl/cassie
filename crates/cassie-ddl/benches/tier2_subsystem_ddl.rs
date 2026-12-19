use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_ddl::constraint_lifecycle::plan_constraint_drop;
use cassie_sql::declarations::FieldConstraint;

mod ddl_subsystem_workloads;

const CONSTRAINTS: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_ddl",
    );
    let case = stress::StressCase::new("owned_constraint_drop_plan", "128").runtime_contract(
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
        let names = (0..CONSTRAINTS)
            .map(|index| format!("bench_unique_{index}"))
            .collect::<Vec<_>>();
        should_drop_only_the_requested_unique_constraint(&constraints, &names);
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                for name in &names {
                    // The planner consumes and mutates an owned copy of the declarations.
                    let plan =
                        plan_constraint_drop("bench_table", constraints.clone(), name, false)
                            .expect("constraint drop plan should succeed")
                            .expect("named constraint should exist");
                    std::hint::black_box(plan);
                }
                u64::try_from(names.len()).expect("operation count fits")
            },
        );
    }
    ddl_subsystem_workloads::measure(&mut runner);
    runner.finish();
}

fn should_drop_only_the_requested_unique_constraint(
    constraints: &[FieldConstraint<()>],
    names: &[String],
) {
    // Arrange
    let index = CONSTRAINTS / 2;
    let name = &names[index];
    // Act
    let plan = plan_constraint_drop("bench_table", constraints.to_vec(), name, false)
        .expect("valid drop")
        .expect("named constraint");
    // Assert
    assert_eq!(plan.constrained_unique_fields, [format!("field_{index}")]);
    assert_eq!(plan.remaining_constraints.len(), CONSTRAINTS);
    for (position, field) in plan.remaining_constraints.iter().enumerate() {
        assert_eq!(field.unique, position != index);
        assert_eq!(
            field.unique_name.as_ref(),
            (position != index).then_some(&names[position])
        );
    }
}
