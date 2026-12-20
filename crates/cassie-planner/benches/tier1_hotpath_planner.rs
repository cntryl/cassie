use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_planner::{used, SelectParts};
use cassie_runtime::controls::{
    ExecutionSettings, QueryCancellationHandle, QueryExecutionControls,
};
use cassie_sql::ast::QueryStatement;

mod planner_bench_support;
mod planner_kernels;

const CTE_VISITS_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_planner",
    );
    let case = stress::StressCase::new("cte_dependency_mask", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_planner/cte",
        ),
        stress::OperationUnit::Plan,
    );
    if runner.is_enabled(&case) {
        let parsed = cassie_sql::parse_statement("WITH cte AS (SELECT 1 AS id) SELECT id FROM cte")
            .expect("benchmark CTE should parse");
        let QueryStatement::Select(select) = parsed.statement else {
            panic!("benchmark CTE should be a SELECT");
        };
        let parts = SelectParts::of(&select);
        let controls = QueryExecutionControls::with_cancellation(
            ExecutionSettings {
                query_timeout_ms: 0,
                ..ExecutionSettings::default()
            },
            Instant::now(),
            QueryCancellationHandle::new(),
        );
        should_select_only_live_dependencies(&controls);
        runner.measure_micro_batch(case, CTE_VISITS_PER_SAMPLE, || {
            let mut masks = 0_u64;
            for _ in 0..CTE_VISITS_PER_SAMPLE {
                let live = used(&parts, &controls).expect("CTE dependency mask should build");
                masks = masks.saturating_add(u64::from(live.contains(0)));
            }
            masks
        });
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
    planner_kernels::run(&mut runner);
    runner.finish();
}

fn should_select_only_live_dependencies(controls: &QueryExecutionControls) {
    // Arrange
    let parsed = cassie_sql::parse_statement("WITH first_cte AS (SELECT 1 AS id), unused AS (SELECT 2 AS id), second_cte AS (SELECT id FROM first_cte) SELECT id FROM second_cte").expect("CTE preflight");
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("expected SELECT")
    };
    // Act
    let live = used(&SelectParts::of(&select), controls).expect("live CTEs");
    // Assert
    assert!(live.contains(0));
    assert!(!live.contains(1));
    assert!(live.contains(2));
    drop(live);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
