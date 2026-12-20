use cassie_bench_support::{performance_benchmarks, stress};
use cassie_catalog::LookupScope;

mod catalog_kernel_workloads;

const LOOKUPS_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_catalog",
    );
    let case = stress::StressCase::new("search_path_lookup", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_catalog/search_path",
        ),
        stress::OperationUnit::Lookup,
    );
    if runner.is_enabled(&case) {
        let search_path = vec!["app".to_owned(), "public".to_owned()];
        let scope = LookupScope {
            database: "postgres",
            search_path: &search_path,
            enforce_database_scope: true,
        };
        should_prepend_only_implicit_catalog(scope);
        runner.measure_micro_batch(case, LOOKUPS_PER_SAMPLE, || {
            let mut count = 0_u64;
            for _ in 0..LOOKUPS_PER_SAMPLE {
                let order = scope.relation_search_order();
                std::hint::black_box(&order);
                count = count.saturating_add(u64::try_from(order.len()).unwrap_or(0));
            }
            count
        });
    }
    catalog_kernel_workloads::run(&mut runner);
    runner.finish();
}

fn should_prepend_only_implicit_catalog(scope: LookupScope<'_>) {
    // Arrange
    let explicit = vec!["app".into(), "pg_catalog".into()];
    // Act
    let implicit_order = scope.relation_search_order();
    let explicit_order = LookupScope {
        search_path: &explicit,
        ..scope
    }
    .relation_search_order();
    // Assert
    assert_eq!(implicit_order, ["pg_catalog", "app", "public"]);
    assert_eq!(explicit_order, ["app", "pg_catalog"]);
}
