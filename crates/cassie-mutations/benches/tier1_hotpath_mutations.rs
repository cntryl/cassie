use std::collections::HashSet;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_mutations::decide_insert_conflict;
use cassie_sql::ast::InsertConflictAction;

const DECISIONS_PER_SAMPLE: u64 = 65_536;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_mutations",
    );
    let case = stress::StressCase::new("insert_conflict_decision", "micro")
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
        runner.measure_micro_batch(case, DECISIONS_PER_SAMPLE, || {
            let mut count = 0_u64;
            for _ in 0..DECISIONS_PER_SAMPLE {
                let conflict_row = if count.is_multiple_of(2) {
                    "benchmark_row"
                } else {
                    "other_row"
                };
                match decide_insert_conflict::<(), std::collections::hash_map::RandomState>(
                    Some(&action),
                    false,
                    Some(conflict_row),
                    false,
                    &affected,
                ) {
                    Ok(decision) => {
                        std::hint::black_box(&decision);
                        count = count.saturating_add(u64::from(matches!(
                            decision,
                            cassie_mutations::InsertConflictDecision::DoUpdate(_)
                        )));
                    }
                    Err(error) => {
                        std::hint::black_box(error);
                        count = count.saturating_add(1);
                    }
                }
            }
            count
        });
    }
    runner.finish();
}
