#[path = "maintenance_workloads/projection_decision_oracles.rs"]
mod projection_decision_oracles;
#[path = "maintenance_workloads/projection_reference_oracles.rs"]
mod projection_reference_oracles;
#[path = "maintenance_workloads/retention_oracles.rs"]
mod retention_oracles;
#[path = "maintenance_workloads/rollup_fixture.rs"]
mod rollup_fixture;
#[path = "maintenance_workloads/rollup_subsystem_oracles.rs"]
mod rollup_subsystem_oracles;
#[path = "maintenance_workloads/tier2.rs"]
mod tier2;

use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_maintenance::retention::{
    complete_cutoff, window, CutoffCompletion, CutoffCompletionInput,
};

const WINDOWS: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_maintenance",
    );
    let case = stress::StressCase::new("retention_window_plan", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            WINDOWS,
            "tier2_subsystem_maintenance/128",
        ),
        stress::OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        should_plan_retention_cutoffs_without_shifting_the_schedule();
        let ticks = (0..WINDOWS)
            .map(|index| {
                let at = 1_728_000_000_000
                    + i64::try_from(index).expect("window index fits") * 86_400_000_000;
                (at, if index % 2 == 0 { "7 days" } else { "24 hours" })
            })
            .collect::<Vec<_>>();
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            64,
            || {
                for &(tick, duration) in &ticks {
                    std::hint::black_box(plan_window(tick, duration));
                }
                u64::try_from(ticks.len()).expect("window count fits")
            },
        );
    }
    tier2::run(&mut runner);
    runner.finish();
}

fn should_plan_retention_cutoffs_without_shifting_the_schedule() {
    // Arrange
    let due = 1_728_000_000_000_i64;
    // Act
    let (threshold, completed) = plan_window(due, "7 days");
    // Assert
    assert_eq!(threshold, 1_123_200_000_000);
    assert_eq!(completed.last_successful_cutoff_us, Some(due));
    assert_eq!(completed.next_due_at_us, Some(due + 86_400_000_000));
    assert_eq!((completed.last_deleted, completed.last_skipped), (7, 1));
    assert_eq!(
        (completed.pending_deleted, completed.pending_skipped),
        (0, 0)
    );
}

fn plan_window(cutoff_us: i64, duration: &str) -> (i64, CutoffCompletion) {
    let at = window::from_micros(cutoff_us).expect("valid cutoff");
    let threshold = window::delete_before(at, duration).expect("valid retention duration");
    let completed = complete_cutoff(CutoffCompletionInput {
        cutoff_us,
        enforce_at_ms: window::millis(at),
        next_due_at_us: Some(cutoff_us),
        pending_deleted: 7,
        pending_skipped: 1,
    })
    .expect("advance daily schedule");
    (
        window::micros(threshold).expect("threshold fits"),
        completed,
    )
}
