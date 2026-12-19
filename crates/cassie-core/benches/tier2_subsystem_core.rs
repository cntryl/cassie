use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_core::request::{RequestMemory, RequestMemoryRefusal, RequestMemoryReservation};

const LEASES: usize = 128;
const BYTES: usize = 256;
const BUDGET: usize = LEASES * BYTES;

#[path = "controls/tier2.rs"]
mod controls;
#[path = "values/tier2.rs"]
mod values;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_core",
    );
    let case = stress::StressCase::new("shared_lease_batch", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            LEASES,
            "tier2_subsystem_core/request_memory",
        ),
        stress::OperationUnit::Batch,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        should_bound_overlapping_leases_and_release_both_budgets();
        let shared = RequestMemory::new(BUDGET);
        let memory = RequestMemory::with_shared_budget(BUDGET + 1, &shared);
        let mut leases = Vec::with_capacity(LEASES);
        runner.measure_counted_batch_with_peak(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            )
            .parameter("bytes_per_lease", BYTES.to_string()),
            128,
            || {
                reserve_batch(&memory, &mut leases);
                std::hint::black_box(&leases);
                leases.clear();
                1
            },
            || memory.peak_bytes(),
        );
        assert_eq!(memory.peak_bytes(), BUDGET);
        assert_eq!(shared.peak_bytes(), BUDGET);
        assert_eq!(memory.current_bytes(), 0);
        assert_eq!(shared.current_bytes(), 0);
    }
    controls::run(&mut runner);
    values::run(&mut runner);
    runner.finish();
}

fn reserve_batch(memory: &RequestMemory, leases: &mut Vec<RequestMemoryReservation>) {
    for _ in 0..LEASES {
        leases.push(memory.reserve(BYTES).expect("shared reservation fits"));
    }
}

fn should_bound_overlapping_leases_and_release_both_budgets() {
    // Arrange
    let shared = RequestMemory::new(BUDGET);
    let memory = RequestMemory::with_shared_budget(BUDGET + 1, &shared);
    let mut leases = Vec::with_capacity(LEASES);
    // Act
    reserve_batch(&memory, &mut leases);
    // Assert
    assert_eq!(leases.len(), LEASES);
    assert!(matches!(
        memory.reserve_classified(1),
        Err(RequestMemoryRefusal::Shared(_))
    ));
    for tracker in [&memory, &shared] {
        assert_eq!(tracker.peak_bytes(), BUDGET);
        assert_eq!(tracker.current_bytes(), BUDGET);
    }
    leases.clear();
    assert_eq!(memory.current_bytes(), 0);
    assert_eq!(shared.current_bytes(), 0);
}
