use std::{hint::black_box, time::Instant};

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, CountedObservation, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};

mod grouping;
mod oracles;
mod projections;

const QUERY_BUDGET_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn run(runner: &mut CassieStressRunner) {
    projections::run(runner);
    grouping::run(runner);
}

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_memory_budget_bytes: QUERY_BUDGET_BYTES,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    )
}

fn released_peak(controls: &QueryExecutionControls) -> u64 {
    assert_eq!(controls.current_query_memory_bytes(), 0);
    let peak = controls.peak_query_memory_bytes();
    assert!(peak <= QUERY_BUDGET_BYTES);
    u64::try_from(peak).expect("query peak fits u64")
}

struct Batch {
    workload: &'static str,
    scale: &'static str,
    rows: usize,
    outputs: usize,
    invocations: usize,
}

impl Batch {
    fn case(&self) -> StressCase {
        StressCase::new(self.workload, self.scale)
            .runtime_contract(
                FixtureDeclaration::new(
                    FixtureClass::Subsystem,
                    self.rows,
                    format!("tier2_subsystem_expressions/{}", self.scale),
                ),
                OperationUnit::Row,
            )
            .parameter(
                "fixture_invocations_per_sample",
                self.invocations.to_string(),
            )
            .parameter("operations_per_invocation", self.rows.to_string())
            .parameter(
                "result_cardinality_per_invocation",
                self.outputs.to_string(),
            )
    }

    fn run<T>(
        &self,
        runner: &mut CassieStressRunner,
        case: StressCase,
        started: Instant,
        mut evaluate: impl FnMut() -> (Vec<T>, Option<u64>),
    ) {
        let operations = u64::try_from(self.rows * self.invocations).expect("sample row count");
        let expected = u64::try_from(self.outputs * self.invocations).expect("sample result count");
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                started.elapsed().as_nanos().max(1).to_string(),
            ),
            move || {
                let mut results = 0_u64;
                let mut peak = None;
                for _ in 0..self.invocations {
                    let (output, memory) = evaluate();
                    results += u64::try_from(black_box(output).len()).expect("batch result count");
                    peak = peak.max(memory);
                }
                Observation {
                    operations,
                    results,
                    peak,
                    expected,
                }
            },
        );
    }
}

struct Observation {
    operations: u64,
    results: u64,
    peak: Option<u64>,
    expected: u64,
}

impl CountedObservation for Observation {
    fn completed_operations(&self) -> u64 {
        self.operations
    }

    fn result_cardinality(&self) -> u64 {
        self.results
    }

    fn candidate_count(&self) -> Option<u64> {
        None
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        self.peak
    }

    fn finish_sample(self) {
        assert_eq!(self.results, self.expected);
    }
}
