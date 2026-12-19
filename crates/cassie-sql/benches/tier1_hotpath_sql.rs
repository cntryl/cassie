use cassie_bench_support::{performance_benchmarks, stress};
use cassie_sql::column_identifier::ColumnIdentifierPath;

const IDENTIFIERS_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_sql",
    );
    let case = stress::StressCase::new("identifier_reference_key", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_sql/identifier",
        ),
        stress::OperationUnit::Key,
    );
    if runner.is_enabled(&case) {
        runner.measure_micro_batch(case, IDENTIFIERS_PER_SAMPLE, || {
            let mut count = 0_u64;
            for index in 0..IDENTIFIERS_PER_SAMPLE {
                let raw = format!("public.\"BenchmarkField{index}\"");
                let key = ColumnIdentifierPath::reference_field_key(&raw);
                std::hint::black_box(&key);
                count = count.saturating_add(u64::from(!key.is_empty()));
            }
            count
        });
    }
    runner.finish();
}
