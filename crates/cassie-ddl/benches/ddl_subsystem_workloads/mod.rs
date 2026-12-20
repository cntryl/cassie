use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, CountedObservation, FixtureDeclaration, OperationUnit, StressCase,
};

mod constraints;
mod foreign_keys;
mod graph_guards;
mod rewrites;
mod types;

pub(super) fn measure(runner: &mut CassieStressRunner) {
    constraints::measure(runner);
    foreign_keys::measure(runner);
    rewrites::measure(runner);
    types::measure(runner);
    graph_guards::measure(runner);
}

fn case(workload: &str, scale: &str, rows: usize, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Subsystem,
            rows,
            format!("tier2_subsystem_ddl/{workload}/{scale}"),
        ),
        unit,
    )
}

fn count(value: usize) -> u64 {
    u64::try_from(value).expect("bounded fixture count fits")
}

struct Observation {
    completed: u64,
    cardinality: u64,
}

impl CountedObservation for Observation {
    fn completed_operations(&self) -> u64 {
        self.completed
    }

    fn result_cardinality(&self) -> u64 {
        self.cardinality
    }

    fn candidate_count(&self) -> Option<u64> {
        None
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        None
    }

    fn finish_sample(self) {}
}

fn measure_observed(
    runner: &mut CassieStressRunner,
    case: StressCase,
    setup_started: Instant,
    invocations: usize,
    expected_cardinality: usize,
    mut run: impl FnMut() -> usize,
) {
    let case = case
        .metadata(
            "setup_time_ns",
            setup_started.elapsed().as_nanos().max(1).to_string(),
        )
        .parameter("fixture_invocations_per_sample", invocations.to_string())
        .parameter("operations_per_fixture", "1")
        .parameter("cardinality_per_fixture", expected_cardinality.to_string());
    runner.measure_counted(case, || {
        let mut total = 0;
        for _ in 0..invocations {
            total += run();
        }
        Observation {
            completed: count(invocations),
            cardinality: count(total),
        }
    });
}
