use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_catalog::state::CatalogState;
use cassie_core::catalog::scope::DatabaseMeta;

mod catalog_subsystem_workloads;

const DATABASES: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_catalog",
    );
    let case = stress::StressCase::new("snapshot_database_lookups", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            DATABASES,
            "tier2_subsystem_catalog/128",
        ),
        stress::OperationUnit::Batch,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let state = CatalogState::<()>::new();
        let names = (0..DATABASES)
            .map(|index| format!("bench_{index}"))
            .collect::<Vec<_>>();
        for (index, name) in names.iter().enumerate() {
            state.register_database(DatabaseMeta::with_physical_family(
                name.as_str(),
                None,
                format!("family_{index}"),
            ));
        }
        should_resolve_snapshot_names_after_live_changes(&state, &names);
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            64,
            || {
                let snapshot = state.detached_at(state.version());
                for name in &names {
                    std::hint::black_box(snapshot.get_database(name).expect("snapshot lookup"));
                }
                1
            },
        );
    }
    catalog_subsystem_workloads::measure(&mut runner);
    runner.finish();
}

fn should_resolve_snapshot_names_after_live_changes(state: &CatalogState, names: &[String]) {
    // Arrange
    let source = state.detached_at(state.version());
    // Act
    let snapshot = source.detached_at(source.version());
    source.unregister_database(&names[0]);
    // Assert
    assert!(!source.database_exists(&names[0]));
    assert!(snapshot.get_database("missing").is_none());
    for (index, name) in names.iter().enumerate() {
        let metadata = snapshot.get_database(name).expect("snapshot lookup");
        assert_eq!(&metadata.name, name);
        assert_eq!(metadata.physical_family, format!("family_{index}"));
    }
}
