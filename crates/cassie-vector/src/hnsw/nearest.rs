//! Which candidates of a graph search still have to be compared by the vectors of their rows.
//!
//! The graph stores each vector normalized, with its length beside it. A distance to it differs
//! from the distance to the vector of the row by a rounding error only. So most candidates are
//! out without a look at their rows.

use super::{graph_distance, GraphDistanceQuery, HnswCandidate};
use crate::types::{DistanceMetric, HnswGraphNode};

/// Drops the candidates that cannot be among the `limit` nearest rows. `candidates` must be in
/// ascending order of distance.
pub fn retain_possible_nearest(candidates: &mut Vec<HnswCandidate>, limit: usize) {
    if candidates.len() <= limit {
        return;
    }
    let farthest = candidates[..limit]
        .iter()
        .map(|candidate| candidate.distance + candidate.distance_error)
        .max_by(f64::total_cmp);
    candidates.retain(|candidate| {
        farthest.is_some_and(|farthest| {
            (candidate.distance - candidate.distance_error)
                .total_cmp(&farthest)
                .is_le()
        })
    });
}

pub(super) fn stored_candidate(
    id: String,
    metric: DistanceMetric,
    query: &GraphDistanceQuery,
    node: &HnswGraphNode,
) -> HnswCandidate {
    HnswCandidate {
        id,
        distance: graph_distance(metric, query, node),
        distance_error: distance_error(metric, query.magnitude, node.magnitude),
    }
}

/// Bounds the rounding error of a distance to a stored vector.
///
/// A stored component is rounded once, and once more when it gets its length back for an L2
/// distance. For a cosine distance the query is rounded as well. Each rounding moves a vector by
/// at most half of `f32::EPSILON` times its length. The bound is twice the sum.
fn distance_error(metric: DistanceMetric, query: f64, stored: f64) -> f64 {
    let scale = match metric {
        DistanceMetric::Cosine => 1.0,
        DistanceMetric::Dot => query * stored,
        DistanceMetric::L2 => stored,
    };
    2.0 * f64::from(f32::EPSILON) * scale
}

#[cfg(test)]
mod tests {
    use super::{retain_possible_nearest, stored_candidate};
    use crate::hnsw::{GraphDistanceQuery, HnswCandidate};
    use crate::types::{DistanceMetric, HnswGraphNode};

    fn candidate(id: &str, distance: f64, distance_error: f64) -> HnswCandidate {
        HnswCandidate {
            id: id.to_string(),
            distance,
            distance_error,
        }
    }

    fn ids(candidates: &[HnswCandidate]) -> Vec<&str> {
        candidates.iter().map(|kept| kept.id.as_str()).collect()
    }

    #[test]
    fn should_keep_each_candidate_that_rounding_could_make_one_of_the_nearest() {
        // Arrange
        let all = [
            candidate("nearest", 1.0, 0.1),
            candidate("last-asked-for", 2.0, 0.1),
            candidate("within-the-errors", 2.2, 0.1),
            candidate("long-vector", 2.5, 0.4),
            candidate("out", 2.6, 0.1),
        ];

        // Act
        let kept = [0, 1, 2, 5, 6].map(|limit| {
            let mut candidates = all.to_vec();
            retain_possible_nearest(&mut candidates, limit);
            candidates.len()
        });
        let mut two = all.to_vec();
        retain_possible_nearest(&mut two, 2);

        // Assert
        assert_eq!(kept, [0, 1, 4, 5, 5]);
        assert_eq!(
            ids(&two),
            [
                "nearest",
                "last-asked-for",
                "within-the-errors",
                "long-vector"
            ]
        );
    }

    /// A component between -1 and 1 times a power of ten between -6 and 6.
    fn component(state: &mut u64) -> f32 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let unit = f32::from(i16::from_ne_bytes([
            (*state >> 40).to_le_bytes()[0],
            (*state >> 48).to_le_bytes()[0],
        ])) / 32_768.0;
        unit * 10.0_f32.powi(i32::from((*state >> 56).to_le_bytes()[0] % 13) - 6)
    }

    #[test]
    fn should_bound_the_difference_to_the_distance_of_the_row() {
        // Arrange
        let mut state = 7;
        let exact = [
            (
                DistanceMetric::Cosine,
                crate::cosine_distance as fn(&[f32], &[f32]) -> f64,
            ),
            (DistanceMetric::Dot, crate::dot_distance),
            (DistanceMetric::L2, crate::l2_distance),
        ];
        let mut largest = [0.0_f64; 3];

        for dimensions in [1, 3, 8, 33] {
            for _ in 0..2_000 {
                let mut vector = || {
                    (0..dimensions)
                        .map(|_| component(&mut state))
                        .collect::<Vec<_>>()
                };
                let (raw, row) = (vector(), vector());
                let query = GraphDistanceQuery::from_query(&raw).expect("query");
                let stored = crate::normalize(&row).expect("stored vector");
                let node = HnswGraphNode {
                    id: String::new(),
                    vector: stored.values,
                    magnitude: stored.magnitude,
                    layers: Vec::new(),
                };
                for ((metric, distance), largest) in exact.iter().zip(&mut largest) {
                    // Act
                    let candidate = stored_candidate(String::new(), *metric, &query, &node);

                    // Assert
                    let difference = (candidate.distance - distance(&raw, &row)).abs();
                    assert!(
                        difference <= candidate.distance_error,
                        "{metric:?}: {difference} exceeds {}",
                        candidate.distance_error
                    );
                    *largest = largest.max(difference / candidate.distance_error);
                }
            }
        }
        assert!(largest.iter().all(|share| *share > 0.05), "{largest:?}");
    }
}
