use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_executor::{validity::Validity, IntegerLanes};

const LANES: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_executor_crate",
    );
    let case = stress::StressCase::new("integer_lane_visit", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            LANES,
            "tier2_subsystem_executor_crate/128",
        ),
        stress::OperationUnit::Row,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let values = (0..LANES)
            .map(|lane| i64::try_from(lane).expect("lane index fits i64"))
            .collect::<Vec<_>>();
        let validity = Validity::AllValid;
        let lanes = IntegerLanes::new(&values, &validity, None, LANES);
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                let mut visited = 0_u64;
                lanes
                    .try_for_each_valid::<()>(
                        |_| Ok(()),
                        |value| {
                            visited = visited.saturating_add(
                                u64::try_from(value).expect("visited lane value is non-negative"),
                            );
                            Ok(())
                        },
                    )
                    .expect("all lanes should visit");
                std::hint::black_box(visited);
                u64::try_from(LANES).unwrap_or(0)
            },
        );
    }
    runner.finish();
}
