use std::collections::{BTreeMap, BTreeSet};
use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_vector::ivfflat;
use cassie_vector::types::{DistanceMetric, IvfFlatTrainingState, NormalizedVectorRecord};
use cassie_vector::{normalize, normalized_vector_source_fingerprint};

use super::{case, measure_observed, record, scalar, Observation};

const WIDE: usize = 384;
const PROBES: usize = 4;

#[derive(Clone, Copy)]
enum Probe {
    L2,
    InnerProduct,
    MissingBounds,
}

const CASES: [(&str, usize, usize, usize, Probe); 5] = [
    ("64-l2-8lists", 64, 8, 3, Probe::L2),
    ("1024-l2-64lists", 1_024, 64, WIDE, Probe::L2),
    ("1024-l2-256lists", 1_024, 256, WIDE, Probe::L2),
    ("1024-ip-64lists", 1_024, 64, WIDE, Probe::InnerProduct),
    ("1024-ip-no-bounds", 1_024, 64, WIDE, Probe::MissingBounds),
];

pub(super) fn measure(runner: &mut CassieStressRunner) {
    for (scale, rows, lists, dimensions, probe) in CASES {
        let (workload, unit) = if matches!(probe, Probe::MissingBounds) {
            ("vector_ivf_probe_fallback", OperationUnit::Request)
        } else {
            ("vector_ivf_probe", OperationUnit::Probe)
        };
        let case = case(workload, scale, rows, unit)
            .parameter("dimensions", dimensions.to_string())
            .parameter("lists", lists.to_string())
            .parameter("probes", PROBES.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let fixture = ProbeFixture::new(rows, lists, dimensions, probe);
        fixture.should_probe_the_exact_top_list_set(probe);
        measure_observed(runner, case, started, 128, || {
            let selected = fixture.probe(probe);
            let observation = if let Some(probed) = &selected {
                Observation::from_counts(probed.len(), probed.len()).with_candidates(probed.len())
            } else {
                assert!(matches!(probe, Probe::MissingBounds));
                Observation::from_counts(1, 0)
            };
            black_box(selected);
            observation
        });
    }
    measure_validation(runner);
}

struct ProbeFixture {
    query: Vec<f32>,
    training: IvfFlatTrainingState,
}

impl ProbeFixture {
    fn new(rows: usize, lists: usize, dimensions: usize, probe: Probe) -> Self {
        let is_l2 = matches!(probe, Probe::L2);
        let records = if is_l2 {
            make_records(rows, dimensions, DistanceMetric::L2)
        } else {
            make_inner_product_records(rows, lists - 1, dimensions)
        };
        let mut training = training(&records, lists, is_l2);
        let query = if is_l2 {
            normalize(&dense_vector(dimensions, 22))
                .expect("finite L2 query")
                .values
        } else {
            let mut query = vec![0.0; dimensions];
            query[0] = 2.0;
            query
        };
        if matches!(probe, Probe::InnerProduct) {
            training.list_bounds = (0..lists)
                .map(|index| {
                    let mut bound = inner_product_center(dimensions, index);
                    if index + 1 == lists {
                        bound[0] = 4_096.0;
                    }
                    bound.push(inner_product_radius(index));
                    bound
                })
                .collect();
        }
        Self { query, training }
    }

    fn probe(&self, probe: Probe) -> Option<BTreeSet<usize>> {
        let query = black_box(&self.query);
        let training = black_box(&self.training);
        match probe {
            Probe::L2 => Some(ivfflat::probe_lists(query, training)),
            Probe::InnerProduct | Probe::MissingBounds => {
                ivfflat::probe_lists_by_inner_product(query, training)
            }
        }
    }

    fn should_probe_the_exact_top_list_set(&self, probe: Probe) {
        // Arrange
        let expected = match probe {
            Probe::L2 => Some(exact_l2_list_set(&self.query, &self.training)),
            Probe::InnerProduct => Some(exact_inner_product_list_set(&self.training)),
            Probe::MissingBounds => None,
        };

        // Act
        let result = self.probe(probe);

        // Assert
        assert_eq!(result, expected);
        if let Some(selected) = result {
            assert_eq!(selected.len(), PROBES);
        }
    }
}

fn exact_l2_list_set(query: &[f32], training: &IvfFlatTrainingState) -> BTreeSet<usize> {
    let mut distances = training
        .centroids
        .iter()
        .enumerate()
        .map(|(index, centroid)| {
            let squared_distance = query
                .iter()
                .zip(centroid)
                .map(|(left, right)| (f64::from(*left) - f64::from(*right)).powi(2))
                .sum::<f64>();
            (index, squared_distance)
        })
        .collect::<Vec<_>>();
    distances.sort_by(|left, right| left.1.total_cmp(&right.1).then(left.0.cmp(&right.0)));
    distances
        .into_iter()
        .take(PROBES)
        .map(|(index, _)| index)
        .collect()
}

fn exact_inner_product_list_set(training: &IvfFlatTrainingState) -> BTreeSet<usize> {
    // Query is [2, 0, ...]. Every occupied list's reach is 2 * (first coordinate + radius).
    // The highest-ranked empty list must be excluded from the result.
    let mut eligible = training
        .list_bounds
        .iter()
        .enumerate()
        .filter(|(index, _)| index + 1 < training.lists)
        .map(|(index, bound)| {
            let edge = f64::from(bound[0]) + f64::from(*bound.last().expect("declared radius"));
            (index, edge)
        })
        .collect::<Vec<_>>();
    eligible.sort_by(|left, right| right.1.total_cmp(&left.1).then(left.0.cmp(&right.0)));
    eligible
        .into_iter()
        .take(PROBES)
        .map(|(index, _)| index)
        .collect()
}

#[derive(Clone, Copy)]
enum Validation {
    Full,
    Stale,
    Compact,
}

struct ValidationFixture {
    records: Vec<NormalizedVectorRecord>,
    training: IvfFlatTrainingState,
    mode: Validation,
    dimensions: usize,
}

impl ValidationFixture {
    fn should_classify_training_compatibility(&self) {
        // Arrange
        let expected = if matches!(self.mode, Validation::Stale) {
            Some("stale-source-fingerprint")
        } else {
            None
        };

        // Act
        let result = self.fallback_reason();

        // Assert
        assert_eq!(result, expected);
    }

    fn fallback_reason(&self) -> Option<&'static str> {
        match self.mode {
            Validation::Full | Validation::Stale => ivfflat::training_fallback_reason(
                black_box(&self.training),
                self.dimensions,
                black_box(&self.records),
            ),
            Validation::Compact => ivfflat::compact_manifest_fallback_reason(
                black_box(&self.training),
                self.dimensions,
                self.records.len(),
            ),
        }
    }
}

fn measure_validation(runner: &mut CassieStressRunner) {
    const ROWS: usize = 1_024;
    const DIMENSIONS: usize = 16;
    const LISTS: usize = 64;
    for (scale, mode) in [
        ("1024-full", Validation::Full),
        ("1024-stale", Validation::Stale),
        ("1024-compact", Validation::Compact),
    ] {
        let case = case("vector_ivf_validate", scale, ROWS, OperationUnit::Batch)
            .parameter("dimensions", DIMENSIONS.to_string())
            .parameter("lists", LISTS.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let mut records = make_records(ROWS, DIMENSIONS, DistanceMetric::L2);
        let mut training = training(&records, LISTS, true);
        match mode {
            Validation::Full => {}
            Validation::Stale => records[0].magnitude += 1.0,
            Validation::Compact => training.assignments.clear(),
        }
        let fixture = ValidationFixture {
            records,
            training,
            mode,
            dimensions: DIMENSIONS,
        };
        fixture.should_classify_training_compatibility();
        measure_observed(runner, case, started, 32, || {
            let fallback = fixture.fallback_reason();
            black_box(fallback);
            Observation::from_counts(1, usize::from(fallback.is_some()))
        });
    }
}

fn make_records(
    rows: usize,
    dimensions: usize,
    metric: DistanceMetric,
) -> Vec<NormalizedVectorRecord> {
    (0..rows)
        .map(|index| {
            let values = dense_vector(dimensions, index);
            let normalized = normalize(&values).expect("finite training member");
            record(
                format!("member-{index:04}"),
                normalized.values,
                normalized.magnitude,
                metric,
            )
        })
        .collect()
}

fn make_inner_product_records(
    rows: usize,
    occupied_lists: usize,
    dimensions: usize,
) -> Vec<NormalizedVectorRecord> {
    (0..rows)
        .map(|index| {
            let list = index % occupied_lists;
            let position = index / occupied_lists;
            let list_size = rows / occupied_lists + usize::from(list < rows % occupied_lists);
            let mut raw = inner_product_center(dimensions, list);
            let radius = inner_product_radius(list);
            // Pair equal positive and negative offsets. The final member of an odd-sized
            // list sits at its center. Mean and radius both follow from the fixture.
            if list_size.is_multiple_of(2) || position + 1 < list_size {
                raw[0] += if position.is_multiple_of(2) {
                    radius
                } else {
                    -radius
                };
            }
            let normalized = normalize(&raw).expect("finite inner-product member");
            record(
                format!("member-{index:04}"),
                normalized.values,
                normalized.magnitude,
                DistanceMetric::Dot,
            )
        })
        .collect()
}

fn inner_product_center(dimensions: usize, list: usize) -> Vec<f32> {
    let mut center = dense_vector(dimensions, list);
    center[0] = scalar(list % 7);
    center
}

fn inner_product_radius(list: usize) -> f32 {
    scalar(list % 9) * 0.5
}

fn dense_vector(dimensions: usize, index: usize) -> Vec<f32> {
    (0..dimensions)
        .map(|coordinate| scalar((coordinate * 37 + index * 13) % 127) - 60.0)
        .collect()
}

fn training(
    records: &[NormalizedVectorRecord],
    lists: usize,
    use_all_lists: bool,
) -> IvfFlatTrainingState {
    let occupied_lists = if use_all_lists { lists } else { lists - 1 };
    let mut list_sizes = vec![0; lists];
    let assignments = records
        .iter()
        .enumerate()
        .map(|(index, record)| {
            let list = index % occupied_lists;
            list_sizes[list] += 1;
            (record.id.clone(), list)
        })
        .collect::<BTreeMap<_, _>>();
    IvfFlatTrainingState {
        version: ivfflat::TRAINING_VERSION,
        source_fingerprint: normalized_vector_source_fingerprint(records),
        row_count: records.len(),
        trained: true,
        lists,
        probes: PROBES,
        training_seed: 1,
        centroid_ids: records
            .iter()
            .take(lists)
            .map(|record| record.id.clone())
            .collect(),
        centroids: records
            .iter()
            .take(lists)
            .map(|record| record.values.clone())
            .collect(),
        assignments,
        list_sizes,
        list_bounds: Vec::new(),
    }
}
