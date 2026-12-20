//! Vector metrics, normalization, and index models and algorithms.

pub mod brute_force;
pub mod cosine;
pub mod dot;
pub mod hnsw;
pub mod index_options;
pub mod ivfflat;
pub mod l2;
pub mod normalized;
mod simd;
pub mod source_fingerprint;
pub mod types;

pub use brute_force::top_k;
pub use cosine::{distance as cosine_distance, score as cosine_score};
pub use dot::{distance as dot_distance, score as dot_score};
pub use l2::{distance as l2_distance, score as l2_score};
pub use normalized::{
    cosine_distance_from_normalized_query, dot_distance_from_normalized_target, normalize,
    NormalizedVector,
};
pub use source_fingerprint::normalized_vector_source_fingerprint;

/// Converts a value to a finite vector coordinate if it fits within the f32 range.
#[must_use]
pub fn f64_to_finite_f32(value: f64) -> Option<f32> {
    const DISCARDED_BITS: u32 = f64::MANTISSA_DIGITS - f32::MANTISSA_DIGITS;
    const DISCARDED_MASK: u64 = (1 << DISCARDED_BITS) - 1;
    const HALFWAY_BITS: u64 = 1 << (DISCARDED_BITS - 1);

    if !value.is_finite() || value < f64::from(f32::MIN) || value > f64::from(f32::MAX) {
        return None;
    }

    // A shortest decimal that round-trips to this f64 cannot cross a
    // distinct f32 midpoint, since every f32 midpoint is itself an f64.
    // With a normal f32 magnitude, that midpoint has exactly the highest
    // discarded significand bit set. Keep decimal rounding there and for
    // subnormal magnitudes, which discard a variable number of bits.
    if value == 0.0
        || (value.abs() >= f64::from(f32::MIN_POSITIVE)
            && value.to_bits() & DISCARDED_MASK != HALFWAY_BITS)
    {
        return cassie_core::types::extended::real::from_f64(value, "vector coordinate").ok();
    }

    value
        .to_string()
        .parse::<f32>()
        .ok()
        .filter(|component| component.is_finite())
}

/// Reconstructs a finite coordinate from a normalized coordinate and its original magnitude.
#[must_use]
pub fn denormalize_f32_component(value: f32, magnitude: f64) -> Option<f32> {
    if !value.is_finite() || value.abs() > 1.0 || !magnitude.is_finite() || magnitude < 0.0 {
        return None;
    }

    let reconstructed = f64::from(value) * magnitude;
    if let Some(component) = f64_to_finite_f32(reconstructed) {
        return Some(component);
    }

    // A normalized coordinate can round up to f32 while its source component
    // was still finite. Clamp only when that rounding interval includes MAX.
    let absolute_value = value.abs();
    if absolute_value == 0.0 {
        return None;
    }
    let previous_value = f32::from_bits(absolute_value.to_bits() - 1);
    let rounding_error = f64::from(absolute_value - previous_value) * 0.5;
    let largest_valid_normalized_value = f64::from(f32::MAX) / magnitude;
    if f64::from(absolute_value) - rounding_error > largest_valid_normalized_value {
        return None;
    }

    Some(if value.is_sign_negative() {
        -f32::MAX
    } else {
        f32::MAX
    })
}

/// Copies the coordinates if every component is finite.
#[must_use]
pub fn finite_f32_vector(values: &[f32]) -> Option<Vec<f32>> {
    values
        .iter()
        .all(|component| component.is_finite())
        .then(|| values.to_vec())
}

#[cfg(test)]
mod coordinate_tests {
    use super::f64_to_finite_f32;

    fn decimal_coordinate_bits(value: f64) -> Option<u32> {
        if !value.is_finite() || value < f64::from(f32::MIN) || value > f64::from(f32::MAX) {
            return None;
        }
        value
            .to_string()
            .parse::<f32>()
            .ok()
            .filter(|component| component.is_finite())
            .map(f32::to_bits)
    }

    #[test]
    fn should_preserve_decimal_rounding_given_normal_coordinate_midpoints() {
        // Arrange
        let lower_coordinates = [
            f32::MIN_POSITIVE,
            0.125,
            1.0_f32.next_down(),
            1.0,
            1.0_f32.next_up(),
            2.0_f32.next_down(),
            31.0,
            f32::MAX.next_down(),
        ];
        let inputs = lower_coordinates
            .into_iter()
            .flat_map(|lower| {
                let midpoint = f64::from(lower).midpoint(f64::from(lower.next_up()));
                [
                    midpoint.next_down().next_down(),
                    midpoint.next_down(),
                    midpoint,
                    midpoint.next_up(),
                    midpoint.next_up().next_up(),
                ]
            })
            .flat_map(|value| [value, -value])
            .collect::<Vec<_>>();

        // Act
        let actual = inputs
            .iter()
            .map(|&value| f64_to_finite_f32(value).map(f32::to_bits));

        // Assert
        for (&input, bits) in inputs.iter().zip(actual) {
            assert_eq!(bits, decimal_coordinate_bits(input), "{input:e}");
        }
    }

    #[test]
    fn should_preserve_decimal_coordinates_given_range_boundaries() {
        // Arrange
        let smallest_coordinate = f64::from(f32::from_bits(1));
        let underflow_midpoint = smallest_coordinate * 0.5;
        let minimum_normal = f64::from(f32::MIN_POSITIVE);
        let maximum = f64::from(f32::MAX);
        let inputs = [
            0.0,
            f64::from_bits(1),
            f64::MIN_POSITIVE,
            underflow_midpoint.next_down(),
            underflow_midpoint,
            underflow_midpoint.next_up(),
            smallest_coordinate,
            minimum_normal.next_down(),
            minimum_normal,
            minimum_normal.next_up(),
            0.1,
            0.333_333_333_333_333_3,
            maximum.next_down(),
            maximum,
            maximum.next_up(),
            f64::MAX,
            f64::INFINITY,
            f64::NAN,
        ]
        .into_iter()
        .flat_map(|value| [value, -value]);

        // Act
        let actual = inputs
            .clone()
            .map(|value| f64_to_finite_f32(value).map(f32::to_bits));

        // Assert
        for (input, bits) in inputs.zip(actual) {
            assert_eq!(bits, decimal_coordinate_bits(input), "{input:e}");
        }
    }
}

#[cfg(test)]
mod benchmark_fixture_tests;
