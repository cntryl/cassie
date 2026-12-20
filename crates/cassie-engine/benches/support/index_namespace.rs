//! Checked CREATE INDEX namespace lookup over retained ordinary table metadata.

use cassie_bench_support::{performance_benchmarks::FixtureClass, stress};
use cassie_engine::benchmark::index_namespace_occupied;
use cassie_engine::catalog::Catalog;
use cassie_engine::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryExecutionControls;
use std::time::Instant;

pub(super) fn measure(runner: &mut stress::CassieStressRunner) {
    for (tables, scale) in [(1, "1-table"), (2_048, "2048-tables")] {
        let case = stress::StressCase::new("index_namespace", scale).runtime_contract(
            stress::FixtureDeclaration::new(
                FixtureClass::Subsystem,
                tables,
                format!("index_namespace/{scale}"),
            ),
            stress::OperationUnit::Lookup,
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let start = Instant::now();
        let catalog = Catalog::new();
        for i in 0..tables {
            catalog
                .register_collection(&format!("postgres.run_{}.table_{}", i / 64, i % 64), vec![]);
        }
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_timeout_ms: 0,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        runner.measure_counted(
            case.metadata("setup_time_ns", start.elapsed().as_nanos().to_string()),
            || {
                let occupied = index_namespace_occupied(
                    &catalog,
                    "postgres.run_0.table_0_label_idx",
                    "postgres",
                    &controls,
                )
                .expect("namespace lookup completes");
                assert!(!occupied, "new index name should be available");
                1_u64
            },
        );
    }
}
