#[path = "mutation_workloads/mod.rs"]
mod mutation_workloads;

use std::collections::HashSet;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_mutations::{decide_insert_conflict, ConflictDecisionError, InsertConflictDecision};
use cassie_sql::ast::InsertConflictAction;

const DECISIONS_PER_SAMPLE: u64 = 65_536;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_mutations",
    );
    let case = stress::StressCase::new("insert_conflict_targets", "micro")
        .metadata("validated_micro", "true")
        .runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Kernel,
                0,
                "tier1_hotpath_mutations/conflict",
            ),
            stress::OperationUnit::Operation,
        );
    if runner.is_enabled(&case) {
        let mut affected = HashSet::<String>::new();
        affected.insert("benchmark_row".to_owned());
        let action = InsertConflictAction::<()>::DoUpdate {
            assignments: Vec::new(),
            filter: None,
        };
        should_detect_duplicate_updates_and_preserve_fresh_targets(&action, &affected);
        runner.measure_micro_batch(case, DECISIONS_PER_SAMPLE, || {
            for index in 0..DECISIONS_PER_SAMPLE {
                let target = if index % 2 == 0 {
                    "benchmark_row"
                } else {
                    "other_row"
                };
                let result = decide_insert_conflict(
                    Some(&action),
                    false,
                    Some(std::hint::black_box(target)),
                    false,
                    &affected,
                );
                let _ = std::hint::black_box(result);
            }
            DECISIONS_PER_SAMPLE
        });
    }
    mutation_workloads::run(&mut runner, performance_benchmarks::BenchmarkTier::Tier1);
    runner.finish();
}

fn should_detect_duplicate_updates_and_preserve_fresh_targets(
    action: &InsertConflictAction<()>,
    affected: &HashSet<String>,
) {
    // Arrange
    let targets = ["benchmark_row", "other_row"];
    // Act
    let decisions = targets
        .map(|target| decide_insert_conflict(Some(action), false, Some(target), false, affected));
    // Assert
    assert_eq!(
        decisions,
        [
            Err(ConflictDecisionError::CardinalityViolation),
            Ok(InsertConflictDecision::DoUpdate("other_row"))
        ]
    );
}
