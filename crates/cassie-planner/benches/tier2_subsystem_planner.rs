use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_planner::{used, SelectParts};
use cassie_runtime::controls::{
    ExecutionSettings, QueryCancellationHandle, QueryExecutionControls,
};
use cassie_sql::ast::QueryStatement;

const STATEMENTS: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_planner",
    );
    let case = stress::StressCase::new("cte_dependency_mask_batch", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            STATEMENTS,
            "tier2_subsystem_planner/128",
        ),
        stress::OperationUnit::Plan,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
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
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                let mut masks = 0_u64;
                for _ in 0..STATEMENTS {
                    let live = used(&parts, &controls).expect("CTE dependency mask should build");
                    masks = masks.saturating_add(u64::from(live.contains(0)));
                }
                std::hint::black_box(masks);
                u64::try_from(STATEMENTS).unwrap_or(0)
            },
        );
    }
    runner.finish();
}
