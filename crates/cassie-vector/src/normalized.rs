use super::simd;

#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedVector {
    pub values: Vec<f32>,
    pub magnitude: f64,
}

/// Normalizes each dimension and returns the resulting vector plus magnitude.
///
/// # Panics
///
/// This function does not panic.
#[must_use]
pub fn normalize(values: &[f32]) -> Option<NormalizedVector> {
    if values.is_empty() {
        return None;
    }

    let mut squared_magnitude = 0.0f64;
    for value in values {
        let value = f64::from(*value);
        if !value.is_finite() {
            return None;
        }
        squared_magnitude += value * value;
        if !squared_magnitude.is_finite() {
            return None;
        }
    }

    let magnitude = squared_magnitude.sqrt();
    if !magnitude.is_finite() {
        return None;
    }

    let values = if magnitude == 0.0 {
        vec![0.0; values.len()]
    } else {
        let mut normalized_values = Vec::with_capacity(values.len());
        for value in values {
            let normalized = f64::from(*value) / magnitude;
            normalized_values.push(super::f64_to_finite_f32(normalized)?);
        }
        normalized_values
    };

    Some(NormalizedVector { values, magnitude })
}

#[must_use]
pub fn dot(left: &[f32], right: &[f32]) -> f64 {
    simd::dot(left, right)
}

#[must_use]
pub fn cosine_distance(left: &[f32], right: &[f32]) -> f64 {
    if left.is_empty() || right.is_empty() || left.len() != right.len() {
        return 1.0;
    }

    1.0 - dot(left, right)
}

#[must_use]
pub fn dot_distance_from_normalized_target(
    query: &[f32],
    normalized_target: &[f32],
    target_magnitude: f64,
) -> f64 {
    if query.is_empty() || normalized_target.is_empty() || query.len() != normalized_target.len() {
        return 0.0;
    }

    -dot(query, normalized_target) * target_magnitude
}

#[must_use]
pub fn cosine_distance_from_normalized_query(
    normalized_query: &[f32],
    normalized_target: &[f32],
) -> f64 {
    if normalized_query.is_empty()
        || normalized_target.is_empty()
        || normalized_query.len() != normalized_target.len()
    {
        return 1.0;
    }

    1.0 - dot(normalized_query, normalized_target)
}

#[cfg(test)]
mod tests {
    fn decimal_normalized_bits(values: &[f32]) -> Option<(u64, Vec<u32>)> {
        if values.is_empty() {
            return None;
        }
        let magnitude = values
            .iter()
            .map(|&value| f64::from(value).powi(2))
            .sum::<f64>()
            .sqrt();
        if !magnitude.is_finite() {
            return None;
        }

        let coordinates = if magnitude == 0.0 {
            vec![0; values.len()]
        } else {
            values
                .iter()
                .map(|&value| {
                    (f64::from(value) / magnitude)
                        .to_string()
                        .parse::<f32>()
                        .map(f32::to_bits)
                        .ok()
                })
                .collect::<Option<Vec<_>>>()?
        };
        Some((magnitude.to_bits(), coordinates))
    }

    #[test]
    fn should_preserve_decimal_normalization_bits() {
        // Arrange
        let smallest_coordinate = f32::from_bits(1);
        let inputs: &[&[f32]] = &[
            &[3.0, 4.0, -0.0],
            &[
                f32::MAX,
                -f32::MAX,
                smallest_coordinate,
                -smallest_coordinate,
            ],
            &[f32::MIN_POSITIVE, smallest_coordinate, -0.0],
            &[smallest_coordinate, -smallest_coordinate],
            &[0.0, -0.0],
            &[],
            &[f32::NAN],
            &[1.0, f32::NEG_INFINITY],
        ];

        // Act
        let results = inputs.iter().map(|values| super::normalize(values));

        // Assert
        for (&values, result) in inputs.iter().zip(results) {
            let bits = result.map(|vector| {
                assert!(vector.values.capacity() <= values.len());
                (
                    vector.magnitude.to_bits(),
                    vector.values.into_iter().map(f32::to_bits).collect(),
                )
            });
            assert_eq!(bits, decimal_normalized_bits(values), "{values:?}");
        }
    }

    #[test]
    fn should_bound_normalized_vector_storage_by_reserved_dimensions() {
        // Arrange
        let dimensions = [1, 3, 8193];

        // Act
        let normalized = dimensions
            .map(|count| super::normalize(&vec![1.0; count]).expect("finite normalized vector"));

        // Assert
        for (vector, count) in normalized.iter().zip(dimensions) {
            assert_eq!(vector.values.len(), count);
            assert!(
                vector.values.capacity() <= count,
                "normalization capacity exceeds the query reservation"
            );
        }
    }
}
