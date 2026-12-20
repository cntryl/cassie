use std::hint::black_box;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_vector::{
    denormalize_f32_component, f64_to_finite_f32, finite_f32_vector, normalize, NormalizedVector,
};

use super::{kernel, measure, measure_varied};

fn should_normalize_signed_unit_coordinates(
    input: &[f32],
    actual: NormalizedVector,
    absolute_bits: u32,
) {
    // Arrange
    let dimensions = u32::try_from(input.len()).expect("dimension fits u32");
    let expected_magnitude = f64::from(dimensions).sqrt();
    let expected_coordinates = input
        .iter()
        .map(|value| absolute_bits | (value.to_bits() & 0x8000_0000));

    // Act
    let actual_coordinates = actual.values.into_iter().map(f32::to_bits);

    // Assert
    assert_eq!(actual.magnitude.to_bits(), expected_magnitude.to_bits());
    assert!(actual_coordinates.eq(expected_coordinates));
}

fn observe_normalized(actual: NormalizedVector) -> u64 {
    let NormalizedVector { values, magnitude } = actual;
    let coordinates = black_box(values.as_slice());
    let first = coordinates.first().copied().unwrap_or_default().to_bits();
    let last = coordinates.last().copied().unwrap_or_default().to_bits();
    magnitude.to_bits() ^ (u64::from(first) << 32) ^ u64::from(last)
}

fn measure_normalization(runner: &mut CassieStressRunner) {
    // Precomputed f32 values of 1/sqrt(dimensions), independent of the
    // normalization implementation. Each input has distinct coordinate signs.
    for (workload, dimensions, absolute_bits) in [
        ("vector_normalize_small7", 7, 0x3ec1_848f),
        ("vector_normalize_wide384", 384, 0x3d51_05ec),
        ("vector_normalize_wide1536", 1536, 0x3cd1_05ec),
    ] {
        measure_varied(
            runner,
            kernel(workload, OperationUnit::Operation)
                .parameter("vector_dimensions", dimensions.to_string()),
            8,
            || {
                std::array::from_fn(|variant| {
                    (0..dimensions)
                        .map(|index| {
                            if variant & (1 << (index % 3)) == 0 {
                                1.0
                            } else {
                                -1.0
                            }
                        })
                        .collect::<Vec<_>>()
                })
            },
            |input| normalize(input).expect("finite signed vector"),
            |input, actual| should_normalize_signed_unit_coordinates(input, actual, absolute_bits),
            observe_normalized,
        );
    }
    measure_varied(
        runner,
        kernel("vector_normalize_zero", OperationUnit::Operation)
            .parameter("vector_dimensions", "9"),
        256,
        || {
            std::array::from_fn(|variant| {
                let mut values = vec![-0.0_f32; 9];
                values[variant] = 0.0;
                values
            })
        },
        |input| normalize(input).expect("zero vector"),
        |_, actual| {
            assert_eq!(actual.magnitude.to_bits(), 0);
            assert_eq!(actual.values.len(), 9);
            assert!(actual.values.iter().all(|value| value.to_bits() == 0));
        },
        observe_normalized,
    );
    measure_varied(
        runner,
        kernel("vector_normalize_invalid", OperationUnit::Operation)
            .parameter("vector_dimensions", "9")
            .parameter("invalid_coordinate", "varied_non_finite"),
        256,
        || {
            std::array::from_fn(|variant| {
                let mut values = vec![1.0; 9];
                values[variant + 1] = if variant.is_multiple_of(2) {
                    f32::NAN
                } else {
                    f32::INFINITY
                };
                values
            })
        },
        |input| normalize(input),
        |_, actual| {
            assert!(actual.is_none());
            assert!(normalize(&[]).is_none());
        },
        |actual| u64::from(actual.is_none()),
    );
}

fn observe_coordinate(actual: Option<f32>) -> u64 {
    actual.map_or(0, |coordinate| u64::from(coordinate.to_bits()) + 1)
}

fn measure_narrowing(runner: &mut CassieStressRunner) {
    let finite = [
        (0.1, 0.1_f32),
        (-0.1, -0.1),
        (0.2, 0.2),
        (-0.2, -0.2),
        (0.3, 0.3),
        (-0.3, -0.3),
        (0.4, 0.4),
        (-0.4, -0.4),
    ];
    // Shortest decimal formatting of these f64 midpoints alternates
    // above and below the exact halfway point for the f32 conversion.
    let midpoint = [
        (1.000_000_059_604_644_8, 0x3f80_0001),
        (-1.000_000_059_604_644_8, 0xbf80_0001),
        (1.000_000_178_813_934_3, 0x3f80_0001),
        (-1.000_000_178_813_934_3, 0xbf80_0001),
        (1.000_000_298_023_223_9, 0x3f80_0003),
        (-1.000_000_298_023_223_9, 0xbf80_0003),
        (1.000_000_417_232_513_4, 0x3f80_0003),
        (-1.000_000_417_232_513_4, 0xbf80_0003),
    ];
    for (name, inputs) in [
        (
            "vector_narrow_finite",
            finite.map(|(value, expected)| (value, expected.to_bits())),
        ),
        ("vector_narrow_midpoint", midpoint),
    ] {
        measure_varied(
            runner,
            kernel(name, OperationUnit::Operation),
            128,
            || inputs,
            |&(value, _)| f64_to_finite_f32(value),
            |&(_, expected), actual| assert_eq!(actual.map(f32::to_bits), Some(expected)),
            observe_coordinate,
        );
    }
    measure_varied(
        runner,
        kernel("vector_narrow_rejected", OperationUnit::Operation),
        128,
        || {
            [2.0, -2.0, 4.0, -4.0, 8.0, -8.0, 16.0, -16.0]
                .map(|factor| f64::from(f32::MAX) * factor)
        },
        |&value| f64_to_finite_f32(value),
        |_, actual| assert!(actual.is_none()),
        observe_coordinate,
    );
}

fn measure_denormalization(runner: &mut CassieStressRunner) {
    measure_varied(
        runner,
        kernel("vector_denormalize_finite", OperationUnit::Operation),
        128,
        || {
            [
                ((-0.25, 8.0), -2.0_f32),
                ((0.25, 8.0), 2.0),
                ((-0.5, 8.0), -4.0),
                ((0.5, 8.0), 4.0),
                ((-0.75, 8.0), -6.0),
                ((0.75, 8.0), 6.0),
                ((-1.0, 8.0), -8.0),
                ((1.0, 8.0), 8.0),
            ]
        },
        |&((value, magnitude), _)| denormalize_f32_component(value, magnitude),
        |&(_, expected), actual| assert_eq!(actual.map(f32::to_bits), Some(expected.to_bits())),
        observe_coordinate,
    );
    // A coordinate rounded to magnitude one can originate from a finite f32.
    // Each excess below half a normalized ULP is inside its rounding interval.
    measure_varied(
        runner,
        kernel("vector_denormalize_clamp", OperationUnit::Operation),
        128,
        || {
            let clamps = [
                2.0_f64.powi(-25),
                2.0_f64.powi(-26),
                2.0_f64.powi(-27),
                2.0_f64.powi(-28),
            ];
            std::array::from_fn(|variant| {
                let sign = if variant.is_multiple_of(2) {
                    1.0_f32
                } else {
                    -1.0
                };
                (sign, f64::from(f32::MAX) * (1.0 + clamps[variant / 2]))
            })
        },
        |&(value, magnitude)| denormalize_f32_component(value, magnitude),
        |&(value, _), actual| {
            let expected = f32::MAX.copysign(value);
            assert_eq!(actual.map(f32::to_bits), Some(expected.to_bits()));
            assert!(denormalize_f32_component(value, f64::from(f32::MAX) * 2.0).is_none());
        },
        observe_coordinate,
    );
}

fn measure_finite_copy(runner: &mut CassieStressRunner) {
    const DIMENSIONS: usize = 384;
    for (name, last) in [
        ("vector_finite_copy", 0.5_f32),
        ("vector_finite_rejected", f32::INFINITY),
    ] {
        measure(
            runner,
            kernel(name, OperationUnit::Operation)
                .parameter("vector_dimensions", DIMENSIONS.to_string()),
            512,
            || {
                let mut values = vec![-0.0; DIMENSIONS];
                values[DIMENSIONS - 1] = last;
                values
            },
            |input| finite_f32_vector(input),
            |input, output| {
                if last.is_finite() {
                    let output = output.expect("all coordinates are finite");
                    assert!(output
                        .into_iter()
                        .map(f32::to_bits)
                        .eq(input.iter().copied().map(f32::to_bits)));
                } else {
                    assert!(output.is_none());
                }
            },
        );
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    measure_normalization(runner);
    measure_narrowing(runner);
    measure_denormalization(runner);
    measure_finite_copy(runner);
}
