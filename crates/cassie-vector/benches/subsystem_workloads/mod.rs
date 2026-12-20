use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, CountedObservation, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_vector::types::{DistanceMetric, NormalizedVectorRecord};

mod exact;
mod graph;
mod ivf;
mod maintenance;
mod roundtrip;

pub(super) fn measure(runner: &mut CassieStressRunner) {
    exact::measure(runner);
    graph::measure(runner);
    maintenance::measure(runner);
    ivf::measure(runner);
    roundtrip::measure(runner);
}

fn case(workload: &str, scale: &str, rows: usize, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Subsystem,
            rows,
            format!("tier2_subsystem_vector/{scale}"),
        ),
        unit,
    )
}

#[derive(Default)]
struct Observation {
    completed: u64,
    cardinality: u64,
    candidates: Option<u64>,
    peak_bytes: Option<u64>,
}

impl Observation {
    fn from_counts(completed: usize, cardinality: usize) -> Self {
        Self {
            completed: count(completed),
            cardinality: count(cardinality),
            ..Self::default()
        }
    }

    fn with_candidates(mut self, candidates: usize) -> Self {
        self.candidates = Some(count(candidates));
        self
    }

    fn with_peak(mut self, peak_bytes: usize) -> Self {
        self.peak_bytes = Some(count(peak_bytes));
        self
    }

    fn add(&mut self, sample: &Self) {
        self.completed += sample.completed;
        self.cardinality += sample.cardinality;
        if let Some(candidates) = sample.candidates {
            *self.candidates.get_or_insert(0) += candidates;
        }
        self.peak_bytes = self.peak_bytes.max(sample.peak_bytes);
    }
}

impl CountedObservation for Observation {
    fn completed_operations(&self) -> u64 {
        self.completed
    }

    fn result_cardinality(&self) -> u64 {
        self.cardinality
    }

    fn candidate_count(&self) -> Option<u64> {
        self.candidates
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        self.peak_bytes
    }

    fn finish_sample(self) {}
}

fn measure_observed(
    runner: &mut CassieStressRunner,
    case: StressCase,
    setup_started: Instant,
    invocations: usize,
    mut run: impl FnMut() -> Observation,
) {
    let case = case
        .metadata(
            "setup_time_ns",
            setup_started.elapsed().as_nanos().max(1).to_string(),
        )
        .parameter("fixture_invocations_per_sample", invocations.to_string());
    runner.measure_counted(case, || {
        let mut total = Observation::default();
        for _ in 0..invocations {
            total.add(&run());
        }
        total
    });
}

fn count(value: usize) -> u64 {
    u64::try_from(value).expect("bounded benchmark count fits u64")
}

fn scalar(value: usize) -> f32 {
    f32::from(u16::try_from(value).expect("bounded benchmark coordinate fits u16"))
}

fn record(
    id: String,
    values: Vec<f32>,
    magnitude: f64,
    metric: DistanceMetric,
) -> NormalizedVectorRecord {
    NormalizedVectorRecord {
        collection: "bench_documents".to_owned(),
        field: "embedding".to_owned(),
        id,
        built_generation: 0,
        dimensions: values.len(),
        metric,
        normalization_version: NormalizedVectorRecord::CURRENT_NORMALIZATION_VERSION,
        payload_available: true,
        magnitude,
        values,
    }
}
