use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, CountedObservation, FixtureDeclaration, OperationUnit, StressCase,
};

use super::catalog_fixtures::{CatalogFixture, CONTEXT_COUNT, TYPE_DECLARATIONS};
use super::coercion_fixtures::coercion_cases;
use super::rewrite_fixtures::RewriteFixture;
use super::stored_definition_fixtures::stored_cases;

const OWNER: &str = "tier2_subsystem_binder_crate";
const INVOCATIONS: usize = 256;

pub fn run(runner: &mut CassieStressRunner) {
    rewrites(runner);
    coercions(runner);
    catalog(runner);
    definitions(runner);
}

fn rewrites(runner: &mut CassieStressRunner) {
    for (scale, source_fields, iterations) in [
        ("mixed-join", 4, 512),
        ("wide-join", 128, 256),
        ("correlated", 2, 512),
        ("reject", 4, 1_024),
    ] {
        let case = subsystem(
            "binder_alias_rewrite",
            scale,
            source_fields,
            OperationUnit::Operation,
        )
        .parameter("fixture_source_fields", source_fields.to_string());
        if runner.is_enabled(&case) {
            let started = Instant::now();
            let fixture = RewriteFixture::new(scale);
            assert_eq!(source_fields, fixture.scope_fields());
            fixture.should_rewrite_exact_expressions_and_leave_queries_to_their_scope_owner();
            measure(runner, case, started, iterations, 4, || {
                fixture
                    .inputs()
                    .map(|template| {
                        let (output, _) = black_box(fixture.rewrite(black_box(template).clone()));
                        u64::from(output.is_ok())
                    })
                    .sum()
            });
        }
    }
}

fn coercions(runner: &mut CassieStressRunner) {
    let case = subsystem(
        "binder_conditional",
        "mixed-coercion",
        8,
        OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let started = Instant::now();
        let fixture = coercion_cases();
        for entry in &fixture {
            entry.should_coerce_exact_arguments_with_the_required_inference_calls();
        }
        measure(runner, case, started, 512, fixture.len(), || {
            fixture
                .iter()
                .map(|coercion| {
                    let (function, _) = black_box(black_box(coercion).coerce());
                    u64::from(!function.args.is_empty())
                })
                .sum()
        });
    }
}

fn catalog(runner: &mut CassieStressRunner) {
    let case = subsystem(
        "binder_catalog",
        "scoped-types",
        TYPE_DECLARATIONS,
        OperationUnit::Statement,
    )
    .parameter("fixture_declarations", TYPE_DECLARATIONS.to_string());
    if runner.is_enabled(&case) {
        let started = Instant::now();
        let fixture = CatalogFixture::new();
        fixture.should_resolve_types_against_the_current_database_and_search_order();
        measure(runner, case, started, INVOCATIONS, CONTEXT_COUNT, || {
            (0..CONTEXT_COUNT)
                .map(|index| u64::from(black_box(fixture.parse(black_box(index))).is_ok()))
                .sum()
        });
    }
}

fn definitions(runner: &mut CassieStressRunner) {
    let case = subsystem(
        "binder_definition_batch",
        "published-and-legacy",
        4,
        OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let started = Instant::now();
        let fixture = stored_cases();
        for definition in &fixture {
            definition.should_admit_the_exact_stored_semantics_version();
        }
        measure(runner, case, started, INVOCATIONS, fixture.len(), || {
            fixture
                .iter()
                .map(|definition| u64::from(black_box(black_box(definition).admit()).is_ok()))
                .sum()
        });
    }
}

fn subsystem(workload: &str, scale: &str, size: usize, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Subsystem,
            size,
            format!("{OWNER}/{workload}/{scale}"),
        ),
        unit,
    )
}

fn measure(
    runner: &mut CassieStressRunner,
    case: StressCase,
    started: Instant,
    invocations: usize,
    operations: usize,
    mut execute: impl FnMut() -> u64,
) {
    let case = case
        .parameter("fixture_invocations_per_sample", invocations.to_string())
        .parameter("operations_per_invocation", operations.to_string())
        .metadata(
            "setup_time_ns",
            started.elapsed().as_nanos().max(1).to_string(),
        );
    let completed = u64::try_from(operations * invocations).expect("bounded completed count fits");
    runner.measure_counted(case, || {
        let accepted = (0..invocations).map(|_| execute()).sum();
        Outcome {
            completed,
            accepted,
        }
    });
}

struct Outcome {
    completed: u64,
    accepted: u64,
}

impl CountedObservation for Outcome {
    fn completed_operations(&self) -> u64 {
        self.completed
    }

    fn result_cardinality(&self) -> u64 {
        self.accepted
    }

    fn candidate_count(&self) -> Option<u64> {
        None
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        None
    }

    fn finish_sample(self) {}
}
