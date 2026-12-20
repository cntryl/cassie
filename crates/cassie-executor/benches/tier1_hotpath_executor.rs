#[path = "support/validity.rs"]
mod validity;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_executor::validity::Validity;

const LANES: usize = 2_048;
const BITMAPS: u64 = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_executor",
    );
    let case = stress::StressCase::new("pack_validity_bitmap", "micro")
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
        let flags = (0..LANES).map(|index| index % 3 != 0).collect::<Vec<_>>();
        should_pack_partial_and_complete_words(&flags);
        runner.measure_micro_batch(
            case.parameter("lanes_per_bitmap", LANES.to_string()),
            BITMAPS,
            || {
                for _ in 0..BITMAPS {
                    std::hint::black_box(Validity::from_flags(std::hint::black_box(&flags)));
                }
                BITMAPS
            },
        );
    }
    validity::measure(&mut runner);
    runner.finish();
}

fn should_pack_partial_and_complete_words(flags: &[bool]) {
    // Arrange
    for size in [63, 64, 65, flags.len()] {
        // Act
        let validity = Validity::from_flags(&flags[..size]);
        // Assert
        assert!(matches!(validity, Validity::Bitmap(_)));
        for (lane, &valid) in flags[..size].iter().enumerate() {
            assert_eq!(validity.is_valid(lane), valid);
        }
    }
}
