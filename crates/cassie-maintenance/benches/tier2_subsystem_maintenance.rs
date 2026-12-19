use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_maintenance::retention::is_due_at;

const WINDOWS: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_maintenance",
    );
    let case = stress::StressCase::new("retention_due_batch", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            WINDOWS,
            "tier2_subsystem_maintenance/128",
        ),
        stress::OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let ticks = (0..WINDOWS)
            .map(|index| {
                let tick = i128::try_from(index).expect("maintenance bench index fits i128");
                let next_due =
                    i64::try_from(index).expect("maintenance bench index fits i64") * 1_000;
                (tick * 1_000_000, next_due)
            })
            .collect::<Vec<_>>();
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                let mut due = 0_u64;
                for (tick, next_due) in &ticks {
                    due = due.saturating_add(u64::from(is_due_at(*tick, *next_due)));
                }
                std::hint::black_box(due);
                u64::try_from(WINDOWS).unwrap_or(0)
            },
        );
    }
    runner.finish();
}
