//! Ranked candidates ordered by sort key and then by document identifier.
//!
//! Both full-text and vector top-k selection keep the worst retained candidate at the top
//! of a max-heap, so the ordering here decides which candidate is evicted first.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// One document candidate with the key used for ordering and the score returned to SQL.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedCandidate {
    /// The key compared ascending; the best candidate has the smallest key.
    pub sort_value: f64,
    /// The score projected into the result row.
    pub score: f64,
    /// The document identifier, used as the tie breaker.
    pub id: String,
}

impl RankedCandidate {
    /// Returns whether `self` ranks strictly ahead of `other`.
    #[must_use]
    pub fn is_better_than(&self, other: &Self) -> bool {
        compare_ranked_candidates(self, other) == Ordering::Less
    }
}

impl Eq for RankedCandidate {}

impl PartialOrd for RankedCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_ranked_candidates(self, other)
    }
}

/// Orders candidates by `sort_value` using `total_cmp`, then by `id`.
#[must_use]
pub fn compare_ranked_candidates(left: &RankedCandidate, right: &RankedCandidate) -> Ordering {
    left.sort_value
        .total_cmp(&right.sort_value)
        .then_with(|| left.id.cmp(&right.id))
}

/// Keeps the best `top_needed` candidates in `top`, evicting the worst when full.
pub fn push_top_k(
    top: &mut BinaryHeap<RankedCandidate>,
    top_needed: usize,
    candidate: RankedCandidate,
) {
    if top.len() < top_needed {
        top.push(candidate);
    } else if top
        .peek()
        .is_some_and(|worst| candidate.is_better_than(worst))
    {
        top.pop();
        top.push(candidate);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BinaryHeap;

    use super::{push_top_k, RankedCandidate};

    fn candidate(sort_value: f64, id: &str) -> RankedCandidate {
        RankedCandidate {
            sort_value,
            score: sort_value,
            id: id.to_string(),
        }
    }

    #[test]
    fn should_evict_the_worst_candidate_when_full() {
        // Arrange
        let mut top = BinaryHeap::new();

        // Act
        push_top_k(&mut top, 2, candidate(3.0, "c"));
        push_top_k(&mut top, 2, candidate(1.0, "a"));
        push_top_k(&mut top, 2, candidate(2.0, "b"));

        // Assert
        let mut retained = top.into_vec();
        retained.sort();
        let ids: Vec<&str> = retained.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b"]);
    }

    #[test]
    fn should_break_sort_value_ties_by_identifier() {
        // Arrange
        let early = candidate(1.0, "a");
        let late = candidate(1.0, "b");

        // Act
        let ordering = early.cmp(&late);

        // Assert
        assert_eq!(ordering, std::cmp::Ordering::Less);
        assert!(early.is_better_than(&late));
    }
}
