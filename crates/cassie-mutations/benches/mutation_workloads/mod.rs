use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::{BenchmarkTier, FixtureClass};
use cassie_bench_support::stress::{
    CassieStressRunner, CountedObservation, FixtureDeclaration, OperationUnit, StressCase,
};

mod assignments;
mod payload;
mod policy;
mod references;
mod tier1;
mod tier2;

pub fn run(runner: &mut CassieStressRunner, tier: BenchmarkTier) {
    match tier {
        BenchmarkTier::Tier1 => tier1::run(runner),
        BenchmarkTier::Tier2 => tier2::run(runner),
        _ => unreachable!("mutation crate registers Tier 1 and Tier 2 workloads"),
    }
}

fn kernel(name: &str, scale: &str, unit: OperationUnit) -> StressCase {
    StressCase::new(name, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Kernel,
            0,
            format!("tier1_hotpath_mutations/{name}/{scale}"),
        ),
        unit,
    )
}

fn subsystem(name: &str, scale: &str, rows: usize, unit: OperationUnit) -> StressCase {
    StressCase::new(name, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Subsystem,
            rows,
            format!("tier2_subsystem_mutations/{name}/{scale}"),
        ),
        unit,
    )
}

fn micro<T>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    start: Instant,
    variants: &[T],
    mut measure: impl FnMut(&T) -> u64,
) {
    const REPEATS: usize = 64;
    let case = case
        .parameter("input_variants", variants.len().to_string())
        .metadata("setup_time_ns", setup_time(start))
        .metadata("validated_micro", "true")
        .metadata("micro_validation", "varied_inputs_accumulated_output");
    runner.measure_micro_batch(case, count(REPEATS * variants.len()), || {
        let mut results = 0;
        for _ in 0..REPEATS {
            for input in black_box(variants) {
                results += measure(input);
            }
        }
        results
    });
}

fn counted(
    runner: &mut CassieStressRunner,
    case: StressCase,
    start: Instant,
    invocations: usize,
    operations: usize,
    mut measure: impl FnMut() -> Sample,
) {
    let case = case
        .parameter("fixture_invocations_per_sample", invocations.to_string())
        .parameter("operations_per_invocation", operations.to_string())
        .metadata("setup_time_ns", setup_time(start));
    runner.measure_counted(case, || {
        let mut total = Sample::default();
        for _ in 0..invocations {
            let observation = measure();
            total.operations += observation.operations;
            total.results += observation.results;
            total.peak = total.peak.max(observation.peak);
        }
        total
    });
}

fn setup_time(start: Instant) -> String {
    start.elapsed().as_nanos().max(1).to_string()
}

fn count(value: usize) -> u64 {
    u64::try_from(value).expect("bounded fixture count")
}

#[derive(Default)]
struct Sample {
    operations: usize,
    results: usize,
    peak: usize,
}

impl Sample {
    fn new(operations: usize, results: usize) -> Self {
        Self {
            operations,
            results,
            peak: 0,
        }
    }
}

impl CountedObservation for Sample {
    fn completed_operations(&self) -> u64 {
        count(self.operations)
    }

    fn result_cardinality(&self) -> u64 {
        count(self.results)
    }

    fn candidate_count(&self) -> Option<u64> {
        None
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        (self.peak != 0).then(|| count(self.peak))
    }

    fn finish_sample(self) {}
}
