use cassie_bench_support::{performance_benchmarks, stress};
use cassie_executor::validity::Validity;

const LANES_PER_SAMPLE: usize = 65_536;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_executor",
    );
    let case = stress::StressCase::new("validity_bitmap_build", "micro")
        .metadata("validated_micro", "true")
        .runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Kernel,
                0,
                "tier1_hotpath_executor/validity",
            ),
            stress::OperationUnit::Operation,
        );
    if runner.is_enabled(&case) {
        let flags = (0..LANES_PER_SAMPLE)
            .map(|index| index % 3 != 0)
            .collect::<Vec<_>>();
        runner.measure_micro_batch(case, LANES_PER_SAMPLE as u64, || {
            let validity = Validity::from_flags(&flags);
            std::hint::black_box(&validity);
            let mut valid = 0_u64;
            for lane in 0..LANES_PER_SAMPLE {
                valid = valid.saturating_add(u64::from(validity.is_valid(lane)));
            }
            valid
        });
    }
    runner.finish();
}
