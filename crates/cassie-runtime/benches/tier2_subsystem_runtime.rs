use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_core::types::Value;
use cassie_runtime::{
    controls::{ExecutionSettings, QueryExecutionControls},
    ColumnMeta, QueryResult,
};

#[path = "json/tier2.rs"]
mod json;
#[path = "lifecycle/tier2.rs"]
mod lifecycle;

const ROWS: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_runtime",
    );
    let case = stress::StressCase::new("materialize_result_rows", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            ROWS,
            "tier2_subsystem_runtime/128",
        ),
        stress::OperationUnit::ResultRow,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let mut fixture = Fixture {
            controls: fresh_controls(),
            column: ColumnMeta::text("title"),
            rows: (0..ROWS)
                .map(|id| vec![Value::String(format!("projection-{id}"))])
                .collect(),
        };
        should_retain_rows_only_for_the_result_lifetime(&fixture);
        fixture.controls = fresh_controls();
        assert_eq!(fixture.controls.peak_query_memory_bytes(), 0);
        runner.measure_counted_batch_with_peak(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            64,
            || {
                let result = std::hint::black_box(fixture.materialize());
                u64::try_from(result.rows().len()).expect("result length fits")
            },
            || fixture.controls.peak_query_memory_bytes(),
        );
        assert!(fixture.controls.peak_query_memory_bytes() > 0);
        assert_eq!(fixture.controls.current_query_memory_bytes(), 0);
    }
    lifecycle::run(&mut runner);
    json::run(&mut runner);
    runner.finish();
}

fn fresh_controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 0,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    )
}

fn should_retain_rows_only_for_the_result_lifetime(fixture: &Fixture) {
    // Arrange
    assert_eq!(fixture.controls.current_query_memory_bytes(), 0);
    // Act
    let result = fixture.materialize();
    // Assert
    assert_eq!(result.rows(), fixture.rows.as_slice());
    assert_eq!(result.columns().len(), 1);
    assert_eq!(result.columns()[0].name, "title");
    assert!(fixture.controls.current_query_memory_bytes() > 0);
    drop(result);
    assert_eq!(fixture.controls.current_query_memory_bytes(), 0);
}

struct Fixture {
    controls: QueryExecutionControls,
    column: ColumnMeta,
    rows: Vec<Vec<Value>>,
}

impl Fixture {
    fn materialize(&self) -> QueryResult {
        let mut builder = QueryResult::try_builder(&self.controls).expect("admit result");
        builder.set_returns_rows();
        builder.try_push_column(&self.column).expect("admit column");
        for row in &self.rows {
            builder.try_push_row(row).expect("admit row");
        }
        builder.finish().expect("finish result")
    }
}
