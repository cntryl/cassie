use cassie_bench_support::{performance_benchmarks, stress};
use cassie_binder::parser::parse_expression;

const EXPRESSIONS_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_binder",
    );
    let case = stress::StressCase::new("expression_parse_rebind", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_binder/expression",
        ),
        stress::OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        runner.measure_micro_batch(case, EXPRESSIONS_PER_SAMPLE, || {
            let mut count = 0_u64;
            for index in 0..EXPRESSIONS_PER_SAMPLE {
                let expr = format!("({index} + 1)");
                let parsed = parse_expression(&expr).expect("benchmark expression should parse");
                std::hint::black_box(&parsed);
                count = count.saturating_add(u64::from(matches!(
                    parsed,
                    cassie_sql::ast::Expr::Binary { .. } | cassie_sql::ast::Expr::IntegerLiteral(_)
                )));
            }
            count
        });
    }
    runner.finish();
}
