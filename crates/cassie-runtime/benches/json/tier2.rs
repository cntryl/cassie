use std::{hint::black_box, time::Instant};

use cassie_bench_support::{
    performance_benchmarks::FixtureClass,
    stress::{CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase},
};
use cassie_runtime::controls::QueryExecutionControls;

#[path = "common.rs"]
mod common;
#[path = "copy_batches.rs"]
mod copy_batches;
#[path = "document_batches.rs"]
mod document_batches;
#[path = "error_batches.rs"]
mod error_batches;

const SCALES: [usize; 3] = [8, 128, 1024];

fn should_match_batch_result<T>(
    fixture: &T,
    limit: Option<usize>,
    exercise: &impl Fn(&T, &QueryExecutionControls, bool),
) -> usize {
    // Arrange
    let controls = common::controls(limit);

    // Act
    exercise(fixture, &controls, true);

    // Assert
    assert_eq!(controls.current_query_memory_bytes(), 0);
    controls.peak_query_memory_bytes()
}

fn batch<T>(
    runner: &mut CassieStressRunner,
    workload: &str,
    rows: usize,
    limit: Option<usize>,
    prepare: impl FnOnce() -> T,
    exercise: impl Fn(&T, &QueryExecutionControls, bool),
) {
    let scale = rows.to_string();
    let case = StressCase::new(workload, scale.as_str()).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Subsystem,
            rows,
            format!("tier2_subsystem_runtime/{scale}"),
        ),
        OperationUnit::Batch,
    );
    if !runner.is_enabled(&case) {
        return;
    }
    let setup_started = Instant::now();
    let fixture = prepare();
    let expected_peak = should_match_batch_result(&fixture, limit, &exercise);
    let controls = common::controls(limit);
    assert_eq!(controls.peak_query_memory_bytes(), 0);
    runner.measure_counted_batch_with_peak(
        common::setup_time(case, setup_started),
        (512 / rows).max(1),
        || {
            exercise(black_box(&fixture), &controls, false);
            1
        },
        || controls.peak_query_memory_bytes(),
    );
    assert_eq!(controls.peak_query_memory_bytes(), expected_peak);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    document_batches::run(runner);
    copy_batches::run(runner);
    error_batches::run(runner);
}
