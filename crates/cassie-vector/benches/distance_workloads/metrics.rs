use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_vector::{
    cosine_distance, cosine_distance_from_normalized_query, dot_distance,
    dot_distance_from_normalized_target, l2_distance,
};

use super::{kernel, measure, measure_varied};

type VectorPair = (Vec<f32>, Vec<f32>);
type Distance = fn(&[f32], &[f32]) -> f64;

struct Metric {
    name: &'static str,
    distance: Distance,
    reference: Distance,
    mismatch: f64,
}

// These fixtures use small integral coordinates. All three sums fit exactly in
// f64, so reduction order cannot change their independent scalar distances.
fn l2_reference(left: &[f32], right: &[f32]) -> f64 {
    let mut squared = 0.0;
    for (&a, &b) in left.iter().zip(right) {
        let difference = f64::from(a) - f64::from(b);
        squared += difference * difference;
    }
    squared.sqrt()
}

fn dot_reference(left: &[f32], right: &[f32]) -> f64 {
    -left
        .iter()
        .zip(right)
        .map(|(&a, &b)| f64::from(a) * f64::from(b))
        .sum::<f64>()
}

fn cosine_reference(left: &[f32], right: &[f32]) -> f64 {
    let left_squared: f64 = left.iter().map(|&value| f64::from(value).powi(2)).sum();
    let right_squared: f64 = right.iter().map(|&value| f64::from(value).powi(2)).sum();
    1.0 + dot_reference(left, right) / (left_squared.sqrt() * right_squared.sqrt())
}

fn signed_pair(dimensions: usize, variant: usize) -> VectorPair {
    let coordinate = |index: usize, multiplier: usize| {
        f32::from(i16::try_from((index * multiplier) % 11).expect("period fits i16")) - 5.0
    };
    (
        (0..dimensions)
            .map(|index| coordinate(index + variant, 1))
            .collect(),
        (0..dimensions)
            .map(|index| coordinate(index + variant * 2 + 1, 3))
            .collect(),
    )
}

fn should_match_reference_distance(observed: f64, expected: f64) {
    // Arrange
    let tolerance = 2.0 * f64::EPSILON * expected.abs().max(1.0);
    // Act
    let deviation = (observed - expected).abs();
    // Assert
    assert!(
        deviation <= tolerance,
        "distance {observed} differs from {expected}"
    );
}

fn measure_metrics(runner: &mut CassieStressRunner) {
    for metric in [
        Metric {
            name: "l2",
            distance: l2_distance,
            reference: l2_reference,
            mismatch: f64::MAX,
        },
        Metric {
            name: "dot",
            distance: dot_distance,
            reference: dot_reference,
            mismatch: -0.0,
        },
        Metric {
            name: "cosine",
            distance: cosine_distance,
            reference: cosine_reference,
            mismatch: 1.0,
        },
    ] {
        for (shape, dimensions) in [("scalar7", 7), ("simd8", 8), ("tail9", 9)] {
            measure_varied(
                runner,
                kernel(
                    format!("vector_{}_{shape}", metric.name),
                    OperationUnit::Distance,
                )
                .parameter("vector_dimensions", dimensions.to_string()),
                512,
                || std::array::from_fn(|variant| signed_pair(dimensions, variant)),
                |(left, right)| (metric.distance)(left, right),
                |(left, right), actual| {
                    should_match_reference_distance(actual, (metric.reference)(left, right));
                },
                f64::to_bits,
            );
        }
        measure(
            runner,
            kernel(
                format!("vector_{}_wide1536", metric.name),
                OperationUnit::Distance,
            )
            .parameter("vector_dimensions", "1536"),
            4096,
            || signed_pair(1536, 0),
            |(left, right)| (metric.distance)(left, right),
            |(left, right), actual| {
                should_match_reference_distance(actual, (metric.reference)(left, right));
            },
        );
        measure_varied(
            runner,
            kernel(
                format!("vector_{}_mismatch", metric.name),
                OperationUnit::Distance,
            )
            .parameter("dimension_pairs", "9x8,8x9,10x9,9x10,11x9,9x11,12x9,9x12"),
            512,
            || {
                let dimensions = [
                    (9, 8),
                    (8, 9),
                    (10, 9),
                    (9, 10),
                    (11, 9),
                    (9, 11),
                    (12, 9),
                    (9, 12),
                ];
                std::array::from_fn(|variant| {
                    let (left_dimensions, right_dimensions) = dimensions[variant];
                    let (mut left, mut right) =
                        signed_pair(left_dimensions.max(right_dimensions), variant);
                    left.truncate(left_dimensions);
                    right.truncate(right_dimensions);
                    (left, right)
                })
            },
            |(left, right)| (metric.distance)(left, right),
            |_, actual| assert_eq!(actual.to_bits(), metric.mismatch.to_bits()),
            f64::to_bits,
        );
    }
}

fn measure_degenerate_metrics(runner: &mut CassieStressRunner) {
    measure_varied(
        runner,
        kernel("vector_cosine_zero", OperationUnit::Distance).parameter("vector_dimensions", "9"),
        512,
        || {
            std::array::from_fn(|variant| {
                let mut values = signed_pair(9, variant).0;
                assert!(values.iter().any(|value| value.abs() > 0.0));
                let zero = vec![if variant.is_multiple_of(2) { 0.0 } else { -0.0 }; 9];
                if variant.is_multiple_of(2) {
                    (values, zero)
                } else {
                    values.reverse();
                    (zero, values)
                }
            })
        },
        |(left, right)| cosine_distance(left, right),
        |_, actual| assert_eq!(actual.to_bits(), 1.0_f64.to_bits()),
        f64::to_bits,
    );

    measure_varied(
        runner,
        kernel("vector_l2_extreme", OperationUnit::Distance).parameter("vector_dimensions", "9"),
        512,
        || {
            std::array::from_fn(|variant| {
                let mut left = vec![0.0; 9];
                let mut right = left.clone();
                let magnitudes = [f32::MAX, f32::MAX / 2.0, f32::MAX / 4.0, f32::MAX / 8.0];
                let magnitude = magnitudes[variant / 2];
                let sign = if variant.is_multiple_of(2) { 1.0 } else { -1.0 };
                left[variant + 1] = magnitude * sign;
                right[variant + 1] = -magnitude * sign;
                (left, right)
            })
        },
        |(left, right)| l2_distance(left, right),
        |(left, right), actual| should_match_reference_distance(actual, l2_reference(left, right)),
        f64::to_bits,
    );
}

fn unit_pair(dimensions: usize) -> VectorPair {
    let mut left = vec![0.0; dimensions];
    for index in [0, 3, 5, dimensions - 1] {
        left[index] = 0.5;
    }
    let mut right = left.clone();
    right[3] = -0.5;
    (left, right)
}

fn measure_normalized_metrics(runner: &mut CassieStressRunner) {
    const DIMENSIONS: usize = 384;
    measure(
        runner,
        kernel("vector_cosine_normalized384", OperationUnit::Distance)
            .parameter("vector_dimensions", DIMENSIONS.to_string()),
        4096,
        || unit_pair(DIMENSIONS),
        |(left, right)| cosine_distance_from_normalized_query(left, right),
        |_, actual| assert_eq!(actual.to_bits(), 0.5_f64.to_bits()),
    );
    measure(
        runner,
        kernel("vector_dot_normalized384", OperationUnit::Distance)
            .parameter("vector_dimensions", DIMENSIONS.to_string()),
        4096,
        || {
            let (mut query, target) = unit_pair(DIMENSIONS);
            for value in &mut query {
                *value *= 4.0;
            }
            (query, target)
        },
        |(left, right)| dot_distance_from_normalized_target(left, right, 4.0),
        |_, actual| assert_eq!(actual.to_bits(), (-8.0_f64).to_bits()),
    );
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    measure_metrics(runner);
    measure_degenerate_metrics(runner);
    measure_normalized_metrics(runner);
}
