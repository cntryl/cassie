#[path = "maintenance_workloads/duration_oracles.rs"]
mod duration_oracles;
#[path = "maintenance_workloads/projection_hotpath_oracles.rs"]
mod projection_hotpath_oracles;
#[path = "maintenance_workloads/retention_failure_oracle.rs"]
mod retention_failure_oracle;
#[path = "maintenance_workloads/rollup_fixture.rs"]
mod rollup_fixture;
#[path = "maintenance_workloads/rollup_hotpath_oracles.rs"]
mod rollup_hotpath_oracles;
#[path = "maintenance_workloads/tier1.rs"]
mod tier1;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_maintenance::retention::{due_window_preparation, DueWindowPreparation, ScheduleState};

const WINDOWS_PER_SAMPLE: u64 = 65_535;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_maintenance",
    );
    let case = stress::StressCase::new("retention_schedule_states", "micro")
        .metadata("validated_micro", "true")
        .runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Kernel,
                0,
                "tier1_hotpath_maintenance/due_window",
            ),
            stress::OperationUnit::Operation,
        );
    if runner.is_enabled(&case) {
        should_classify_schedule_states();
        let inputs = schedule_inputs();
        runner.measure_micro_batch(case, WINDOWS_PER_SAMPLE, || {
            for _ in 0..WINDOWS_PER_SAMPLE / 5 {
                for (state, pending, next) in std::hint::black_box(inputs) {
                    std::hint::black_box(due_window_preparation(state, pending, next));
                }
            }
            WINDOWS_PER_SAMPLE
        });
    }
    tier1::run(&mut runner);
    runner.finish();
}

fn should_classify_schedule_states() {
    // Arrange
    let cases = schedule_inputs();
    // Act
    let result = cases.map(|(state, pending, next)| due_window_preparation(state, pending, next));
    // Assert
    assert_eq!(
        result,
        [
            DueWindowPreparation::NoSchedule,
            DueWindowPreparation::NotDue,
            DueWindowPreparation::ContinuePending,
            DueWindowPreparation::CheckDueAt(2_000),
            DueWindowPreparation::MissingNextDue
        ]
    );
}

fn schedule_inputs() -> [(ScheduleState, Option<i64>, Option<i64>); 5] {
    [
        (ScheduleState::Unscheduled, None, None),
        (ScheduleState::Suspended, None, Some(2_000)),
        (ScheduleState::Active, Some(1_000), Some(2_000)),
        (ScheduleState::Active, None, Some(2_000)),
        (ScheduleState::Active, None, None),
    ]
}
