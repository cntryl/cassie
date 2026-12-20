#[path = "support/integer_lanes.rs"]
mod integer_lanes;
#[path = "support/merge_walk.rs"]
mod merge_walk;
#[path = "support/numeric_keys.rs"]
mod numeric_keys;
#[path = "support/ranked_top_k.rs"]
mod ranked_top_k;

use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_core::types::Value;
use cassie_executor::{aggregate::numeric::NumericSum, validity::Validity, IntegerLanes};

const LANES: usize = 256;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_executor_crate",
    );
    let case = stress::StressCase::new("selected_integer_sum", "256").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            LANES,
            "tier2_subsystem_executor_crate/256",
        ),
        stress::OperationUnit::Batch,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let values = (0..LANES)
            .map(|lane| i64::try_from(lane).expect("lane index fits i64"))
            .collect::<Vec<_>>();
        let flags = (0..LANES).map(|lane| lane % 3 != 0).collect::<Vec<_>>();
        let validity = Validity::from_flags(&flags);
        // Odd positions make the logical lane and physical validity bit disagree.
        let positions = (1..LANES).step_by(2).collect::<Vec<_>>();
        let lanes = IntegerLanes::new(&values, &validity, Some(&positions), positions.len());
        should_sum_only_selected_non_null_integers(&lanes);
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            )
            .parameter("selected_lanes", positions.len().to_string()),
            2048,
            || {
                std::hint::black_box(aggregate(std::hint::black_box(&lanes)));
                1
            },
        );
    }
    integer_lanes::measure(&mut runner);
    merge_walk::measure(&mut runner);
    numeric_keys::measure(&mut runner);
    ranked_top_k::measure(&mut runner);
    runner.finish();
}

fn subsystem_case(workload: &str, scale: &str, rows: usize) -> stress::StressCase {
    stress::StressCase::new(workload, scale).runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            rows,
            format!("tier2_subsystem_executor_crate/{workload}/{scale}"),
        ),
        stress::OperationUnit::Batch,
    )
}

fn should_sum_only_selected_non_null_integers(lanes: &IntegerLanes<'_>) {
    // Arrange
    let expected = (1_i64..256)
        .step_by(2)
        .filter(|value| value % 3 != 0)
        .sum::<i64>();
    // Act
    let (value, count) = aggregate(lanes);
    // Assert
    assert_eq!(value, Value::Int64(expected));
    assert_eq!(count, 85);
}

fn aggregate(lanes: &IntegerLanes<'_>) -> (Value, usize) {
    let mut sum = NumericSum::default();
    let mut count = 0;
    lanes
        .try_for_each_valid::<()>(
            |_| Ok(()),
            |value| {
                sum.add_int(value);
                count += 1;
                Ok(())
            },
        )
        .expect("valid selected lanes");
    (sum.finish_value().expect("integer SUM"), count)
}
