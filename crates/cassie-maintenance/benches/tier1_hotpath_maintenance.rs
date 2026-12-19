use cassie_bench_support::{performance_benchmarks, stress};
use cassie_maintenance::retention::{due_window_preparation, ScheduleState};

const WINDOWS_PER_SAMPLE: u64 = 65_536;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_maintenance",
    );
    let case = stress::StressCase::new("retention_due_window", "micro")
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
        runner.measure_micro_batch(case, WINDOWS_PER_SAMPLE, || {
            let mut count = 0_u64;
            for index in 0..WINDOWS_PER_SAMPLE {
                let pending = (index % 2 == 0).then_some(1_000_i64);
                let next = (index % 3 != 0).then_some(2_000_i64);
                let result = due_window_preparation(ScheduleState::Active, pending, next);
                std::hint::black_box(result);
                count = count.saturating_add(u64::from(!matches!(
                    result,
                    cassie_maintenance::retention::DueWindowPreparation::NoSchedule
                )));
            }
            count
        });
    }
    runner.finish();
}
