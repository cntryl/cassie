//! Executor mechanisms one statement at a time: each shape isolates one
//! mechanism (see `support/operator_shapes.rs`) and runs warm at two table
//! scales, so cost per row and fixed cost per statement separate.

#[path = "support/operator_shapes.rs"]
mod operator_shapes;

use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use operator_shapes::{Fixture, Scale, SCALES, SHAPES};

const STATEMENTS_PER_SAMPLE: usize = 4;
const WARM_RUNS: usize = 4;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_operator_shapes",
    );
    for scale in SCALES {
        let cases = SHAPES
            .iter()
            .map(|(shape, rows)| (declared_case(shape, scale, *rows), *shape))
            .filter(|(case, _)| runner.is_enabled(case))
            .collect::<Vec<_>>();
        if cases.is_empty() {
            continue;
        }
        let started = Instant::now();
        let fixture = Fixture::seed(scale);
        let setup_time_ns = started.elapsed().as_nanos().max(1).to_string();
        for (case, shape) in cases {
            let path = fixture.check(shape);
            for _ in 0..WARM_RUNS {
                fixture.run(shape);
            }
            let work = fixture.work(shape);
            let metrics = fixture.cassie.clone();
            let case = case
                .metadata("setup_time_ns", setup_time_ns.clone())
                .parameter("work_per_statement", work.to_string())
                .metadata("access_path", path)
                .runtime_evidence(move || metrics.metrics());
            runner.measure_counted_batch(case, STATEMENTS_PER_SAMPLE, || {
                fixture.run(shape);
                work
            });
        }
    }
    runner.finish();
}

fn declared_case(shape: &str, scale: Scale, rows: bool) -> stress::StressCase {
    stress::StressCase::new(shape, scale.name).runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            scale.rows,
            format!("tier2_subsystem_operator_shapes/{}", scale.name),
        ),
        if rows {
            stress::OperationUnit::Row
        } else {
            stress::OperationUnit::Statement
        },
    )
}
