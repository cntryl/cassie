use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;
use cassie_planner::optimizer::{join_order, join_required_columns, optimize_inner_joins};
use cassie_sql::ast::{QuerySource, QueryStatement};
use std::collections::HashMap;

mod planner_batches;
mod planner_bench_support;

const SQL: &str = "SELECT facts.id FROM facts JOIN accounts ON facts.account_id = accounts.id JOIN regions ON accounts.region_id = regions.id";

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_planner",
    );
    let case = stress::StressCase::new("optimize_inner_joins", "3-relations").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            3,
            "tier2_subsystem_planner/3-relations",
        ),
        stress::OperationUnit::Plan,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let parsed = cassie_sql::parse_statement(SQL).expect("join SQL");
        let QueryStatement::Select(select) = parsed.statement else {
            panic!("expected SELECT");
        };
        let stats = [("facts", 1024), ("accounts", 128), ("regions", 8)]
            .into_iter()
            .map(|(name, row_count)| {
                (
                    name.to_owned(),
                    CollectionCardinalityStats {
                        row_count,
                        hydrated: true,
                        ..CollectionCardinalityStats::default()
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        should_reorder_small_inputs_and_preserve_join_dependencies(&select.source, &stats);
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            128,
            || {
                std::hint::black_box(optimize_inner_joins(select.source.clone(), &stats));
                1
            },
        );
    }
    planner_batches::run(&mut runner);
    runner.finish();
}

fn should_reorder_small_inputs_and_preserve_join_dependencies(
    source: &QuerySource,
    stats: &HashMap<String, CollectionCardinalityStats>,
) {
    // Arrange
    assert_eq!(join_order(source), ["facts", "accounts", "regions"]);
    // Act
    let plan = optimize_inner_joins(source.clone(), stats);
    // Assert
    assert_eq!(join_order(&plan), ["regions", "accounts", "facts"]);
    assert_eq!(
        join_required_columns(&plan),
        [
            "accounts.id",
            "accounts.region_id",
            "facts.account_id",
            "regions.id"
        ]
    );
}
