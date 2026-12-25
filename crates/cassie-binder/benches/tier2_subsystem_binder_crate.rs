#[path = "binder_workloads/catalog_fixtures.rs"]
mod catalog_fixtures;
#[path = "binder_workloads/coercion_fixtures.rs"]
mod coercion_fixtures;
#[path = "binder_workloads/namespace_fixtures.rs"]
mod namespace_fixtures;
#[path = "binder_workloads/rewrite_fixtures.rs"]
mod rewrite_fixtures;
#[path = "binder_workloads/stored_definition_fixtures.rs"]
mod stored_definition_fixtures;
#[path = "binder_workloads/tier2.rs"]
mod tier2;

use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_binder::aliases::{qualifier, resolve_reference, AliasResolutionError, Namespace};

const FIELDS: usize = 64;

const REFERENCES: usize = FIELDS * 2;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_binder_crate",
    );
    let case = stress::StressCase::new("resolve_aliased_columns", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            REFERENCES,
            "tier2_subsystem_binder_crate/128",
        ),
        stress::OperationUnit::Lookup,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let namespaces = ["a", "b"].map(|name| Namespace {
            name: name.to_owned(),
            qualifier: qualifier(name),
            fields: (0..FIELDS)
                .map(|i| (format!("item_{i}"), format!("field_{i}")))
                .collect(),
            reserved_identity: false,
            identities: Vec::new(),
            hidden: Vec::new(),
            qualifier_only: false,
            function_value: false,
            nullable: false,
        });
        let references = namespaces
            .iter()
            .flat_map(|space| {
                space
                    .fields
                    .iter()
                    .map(move |(visible, _)| format!("{}.{visible}", space.name))
            })
            .collect::<Vec<_>>();
        should_lower_visible_aliases_and_reject_ambiguous_names(&namespaces, &references);
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            32,
            || {
                for name in &references {
                    std::hint::black_box(
                        resolve_reference(name, &namespaces, false).expect("qualified reference"),
                    );
                }
                u64::try_from(references.len()).expect("lookup count fits")
            },
        );
    }
    tier2::run(&mut runner);
    runner.finish();
}

fn should_lower_visible_aliases_and_reject_ambiguous_names(
    namespaces: &[Namespace],
    references: &[String],
) {
    // Arrange
    assert_eq!(references.len(), REFERENCES);
    // Act
    let ambiguous = resolve_reference("item_0", namespaces, false);
    let missing = resolve_reference("a.missing", namespaces, false);
    // Assert
    assert!(matches!(
        ambiguous,
        Err(AliasResolutionError::AmbiguousColumn(_))
    ));
    assert!(matches!(
        missing,
        Err(AliasResolutionError::UndefinedColumn(_))
    ));
    for (index, reference) in references.iter().enumerate() {
        let physical = resolve_reference(reference, namespaces, false).expect("qualified name");
        assert_eq!(
            physical,
            format!(
                "{}.field_{}",
                namespaces[index / FIELDS].qualifier,
                index % FIELDS
            )
        );
    }
}
