use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_catalog::state::CatalogState;
use cassie_core::catalog::scope::DatabaseMeta;

const DATABASES: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_catalog",
    );
    let case = stress::StressCase::new("catalog_database_map_batch", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            DATABASES,
            "tier2_subsystem_catalog/128",
        ),
        stress::OperationUnit::Lookup,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let state = CatalogState::<()>::new();
        for index in 0..DATABASES {
            state.register_database(DatabaseMeta::with_physical_family(
                format!("bench_{index}"),
                None,
                format!("family_{index}"),
            ));
        }
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                let mut found = 0_u64;
                for index in 0..DATABASES {
                    found = found.saturating_add(u64::from(
                        state.get_database(&format!("bench_{index}")).is_some(),
                    ));
                }
                std::hint::black_box(found);
                u64::try_from(DATABASES).unwrap_or(0)
            },
        );
    }
    runner.finish();
}
