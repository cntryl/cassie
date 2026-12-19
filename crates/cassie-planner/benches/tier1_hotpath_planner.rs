use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_planner::{used, SelectParts};
use cassie_runtime::controls::{
    ExecutionSettings, QueryCancellationHandle, QueryExecutionControls,
};
use cassie_sql::ast::QueryStatement;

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
            ExecutionSettings::default(),
            Instant::now(),
            QueryCancellationHandle::new(),
        );
        runner.measure_micro_batch(case, CTE_VISITS_PER_SAMPLE, || {
            let mut masks = 0_u64;
            for _ in 0..CTE_VISITS_PER_SAMPLE {
                let live = used(&parts, &controls).expect("CTE dependency mask should build");
                masks = masks.saturating_add(u64::from(live.contains(0)));
            }
            masks
        });
    }
    runner.finish();
}
