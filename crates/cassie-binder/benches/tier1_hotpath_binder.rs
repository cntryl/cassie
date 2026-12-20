#[path = "binder_workloads/alias_fixtures.rs"]
mod alias_fixtures;
#[path = "binder_workloads/definition_fixtures.rs"]
mod definition_fixtures;
#[path = "binder_workloads/namespace_fixtures.rs"]
mod namespace_fixtures;
#[path = "binder_workloads/tier1.rs"]
mod tier1;
#[path = "binder_workloads/type_fixtures.rs"]
mod type_fixtures;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_binder::conditional::common_case_type;
use cassie_core::types::DataType;

const TYPES_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_binder",
    );
    let case = stress::StressCase::new("common_case_type", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_binder/common_type",
        ),
        stress::OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        should_select_common_case_result_type();
        runner.measure_micro_batch(case, TYPES_PER_SAMPLE, || {
            for _ in 0..TYPES_PER_SAMPLE {
                std::hint::black_box(common_case_type(
                    std::hint::black_box(DataType::Int),
                    std::hint::black_box(DataType::BigInt),
                ));
            }
            TYPES_PER_SAMPLE
        });
    }
    tier1::run(&mut runner);
    runner.finish();
}

fn should_select_common_case_result_type() {
    // Arrange
    let inputs = [
        (DataType::Int, DataType::BigInt),
        (DataType::Null, DataType::Text),
        (DataType::Text, DataType::Int),
    ];
    // Act
    let actual = inputs.map(|(left, right)| common_case_type(left, right));
    // Assert
    assert_eq!(actual, [Some(DataType::BigInt), Some(DataType::Text), None]);
}
