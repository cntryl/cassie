#[path = "support/key_frames.rs"]
mod key_frames;

use cassie_bench_support::{performance_benchmarks, stress};

use cassie_storage::adapter::benchmark_row_key_round_trip;

const KEYS_PER_SAMPLE: u64 = 64;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_keys",
    );
    let case = stress::StressCase::new("prebuilt_id_key_round_trip", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_keys/micro",
        ),
        stress::OperationUnit::Key,
    );
    if runner.is_enabled(&case) {
        let ids = (0..KEYS_PER_SAMPLE)
            .map(|index| format!("doc-{index}"))
            .collect::<Vec<_>>();
        should_decode_the_original_row_ids(&ids);
        runner.measure_micro_batch(case, KEYS_PER_SAMPLE, || {
            for id in &ids {
                let key =
                    benchmark_row_key_round_trip(7, id).expect("benchmark key should round trip");
                std::hint::black_box(key);
            }
            KEYS_PER_SAMPLE
        });
    }
    key_frames::measure(&mut runner);
    runner.finish();
}

fn should_decode_the_original_row_ids(ids: &[String]) {
    // Arrange
    let mut keys = std::collections::BTreeSet::new();
    for id in ids {
        // Act
        let (key, decoded) = benchmark_row_key_round_trip(7, id).expect("valid row key");
        // Assert
        assert_eq!(&decoded, id);
        assert!(keys.insert(key));
    }
}
