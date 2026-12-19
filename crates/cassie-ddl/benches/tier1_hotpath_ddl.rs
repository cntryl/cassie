use cassie_bench_support::{performance_benchmarks, stress};
use cassie_ddl::constraint_lifecycle::assign_composite_primary_key_name;
use cassie_sql::declarations::FieldConstraint;

mod ddl_kernel_workloads;

const ASSIGNMENTS_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_ddl",
    );
    let case = stress::StressCase::new("assign_prebuilt_key_name", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_ddl/composite_name",
        ),
        stress::OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        should_assign_one_generated_name_to_both_fields();
        let mut fields = primary_key_fields();
        runner.measure_micro_batch(case, ASSIGNMENTS_PER_SAMPLE, || {
            for _ in 0..ASSIGNMENTS_PER_SAMPLE {
                assign_composite_primary_key_name("bench_table", &mut fields);
                std::hint::black_box(&fields);
                for field in &mut fields {
                    field.primary_key_name = None;
                }
            }
            ASSIGNMENTS_PER_SAMPLE
        });
    }
    ddl_kernel_workloads::run(&mut runner);
    runner.finish();
}

fn should_assign_one_generated_name_to_both_fields() {
    // Arrange
    let mut fields = primary_key_fields();
    // Act
    assign_composite_primary_key_name("bench_table", &mut fields);
    // Assert
    assert!(fields
        .iter()
        .all(|field| field.primary_key_name.as_deref() == Some("bench_table_pkey")));
}

fn primary_key_fields() -> [FieldConstraint<()>; 2] {
    ["id", "tenant"].map(|name| {
        let mut field = FieldConstraint::new(name);
        field.primary_key = true;
        field
    })
}
