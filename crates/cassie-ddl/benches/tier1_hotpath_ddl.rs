use cassie_bench_support::{performance_benchmarks, stress};
use cassie_ddl::constraint_lifecycle::assign_composite_primary_key_name;
use cassie_sql::declarations::FieldConstraint;

const ASSIGNMENTS_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_ddl",
    );
    let case = stress::StressCase::new("composite_primary_key_name", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_ddl/composite_name",
        ),
        stress::OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        runner.measure_micro_batch(case, ASSIGNMENTS_PER_SAMPLE, || {
            let mut count = 0_u64;
            for _ in 0..ASSIGNMENTS_PER_SAMPLE {
                let mut fields = vec![
                    FieldConstraint::<()>::new("id"),
                    FieldConstraint::<()>::new("tenant"),
                ];
                fields[0].primary_key = true;
                fields[1].primary_key = true;
                assign_composite_primary_key_name("bench_table", &mut fields);
                std::hint::black_box(&fields);
                count =
                    count.saturating_add(u64::from(fields.iter().all(|field| field.primary_key)));
            }
            count
        });
    }
    runner.finish();
}
