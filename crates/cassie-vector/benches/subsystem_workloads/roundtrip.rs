use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_vector::types::DistanceMetric;
use cassie_vector::{ivfflat, normalize};

use super::{case, measure_observed, record, scalar, Observation};

const ROWS: usize = 64;
const DIMENSIONS: usize = 384;
const NONZERO: usize = 256;

fn should_reconstruct_the_declared_raw_coordinates(input: &[(String, Vec<f32>)]) {
    // Arrange
    let expected = input
        .iter()
        .map(|(_, raw)| raw.iter().map(|value| value.to_bits()));

    // Act
    let restored = reconstruct(input);

    // Assert
    assert_eq!(restored.len(), input.len());
    for (reconstructed, raw) in restored.iter().zip(expected) {
        assert!(reconstructed.iter().map(|value| value.to_bits()).eq(raw));
    }
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    let case = case(
        "vector_normalized_roundtrip",
        "64-wide-384",
        ROWS,
        OperationUnit::Operation,
    )
    .parameter("dimensions", DIMENSIONS.to_string())
    .parameter("nonzero_dimensions", NONZERO.to_string());
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let input = (0..ROWS)
        .map(|row| {
            let coordinate = scalar(row + 1);
            // All rows have norm 16 * coordinate and exact ±1/16 unit components.
            let mut raw = (0..NONZERO)
                .map(|index| {
                    if index % 2 == 0 {
                        coordinate
                    } else {
                        -coordinate
                    }
                })
                .collect::<Vec<_>>();
            raw.resize(DIMENSIONS, 0.0);
            (format!("wide-{row:04}"), raw)
        })
        .collect::<Vec<_>>();
    should_reconstruct_the_declared_raw_coordinates(&input);
    measure_observed(runner, case, started, 4, || {
        let restored = reconstruct(black_box(&input));
        let observation = Observation::from_counts(restored.len(), restored.len());
        black_box(restored);
        observation
    });
}

fn reconstruct(input: &[(String, Vec<f32>)]) -> Vec<Vec<f32>> {
    input
        .iter()
        .map(|(id, raw)| {
            let normalized = normalize(raw).expect("finite raw coordinates");
            let record = record(
                id.clone(),
                normalized.values,
                normalized.magnitude,
                DistanceMetric::L2,
            );
            ivfflat::denormalized_vector(&record)
                .expect("reconstruct finite normalized coordinates")
        })
        .collect()
}
