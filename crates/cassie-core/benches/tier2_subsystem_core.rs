use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_core::request::RequestMemory;

const RESERVATIONS_PER_SAMPLE: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_core",
    );
    let case = stress::StressCase::new("request_memory_reserve_release_batch", "128")
        .runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Subsystem,
                128,
                "tier2_subsystem_core/request_memory",
            ),
            stress::OperationUnit::Request,
        );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let memory = RequestMemory::new(128 * 1024);
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                let mut reserved = 0_u64;
                for _ in 0..RESERVATIONS_PER_SAMPLE {
                    let lease = memory
                        .reserve(256)
                        .expect("benchmark request reservation should fit");
                    reserved = reserved.saturating_add(u64::try_from(lease.bytes()).unwrap_or(0));
                    drop(lease);
                }
                std::hint::black_box(reserved);
                u64::try_from(RESERVATIONS_PER_SAMPLE).unwrap_or(0)
            },
        );
    }
    runner.finish();
}
