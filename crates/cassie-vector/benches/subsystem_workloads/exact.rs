use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_vector::{l2_distance, top_k};

use super::{case, measure_observed, scalar, Observation};

const QUERY: [f32; 3] = [0.0, 0.0, 0.0];

#[derive(Clone, Copy)]
enum InputOrder {
    Shuffled,
    Ascending,
    Descending,
    Ties,
    OrderedPrefix,
}

const CASES: [(&str, usize, usize, InputOrder); 11] = [
    ("64-shuffled", 64, 20, InputOrder::Shuffled),
    ("1024-shuffled", 1_024, 20, InputOrder::Shuffled),
    ("1024-ascending", 1_024, 20, InputOrder::Ascending),
    ("1024-descending", 1_024, 20, InputOrder::Descending),
    ("1024-ties", 1_024, 20, InputOrder::Ties),
    ("1024-ordered-prefix", 1_024, 20, InputOrder::OrderedPrefix),
    ("1024-k0", 1_024, 0, InputOrder::Shuffled),
    ("1024-k1", 1_024, 1, InputOrder::Shuffled),
    ("1024-k511", 1_024, 511, InputOrder::Shuffled),
    ("1024-k512", 1_024, 512, InputOrder::Shuffled),
    ("2048-shuffled", 2_048, 20, InputOrder::Shuffled),
];

fn should_match_full_sort_for_every_retained_candidate(input: &[(String, Vec<f32>)], limit: usize) {
    // Arrange
    // Only the first coordinate differs, so the exact Euclidean distance is its absolute value.
    let mut ranked = input
        .iter()
        .map(|(id, values)| (id.as_str(), f64::from(values[0]).abs()))
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| left.1.total_cmp(&right.1).then(left.0.cmp(right.0)));
    ranked.truncate(limit);

    // Act
    let result = top_k(&QUERY, input.to_vec(), limit, l2_distance);
    let observed = result
        .iter()
        .map(|(id, score)| (id.as_str(), score.to_bits()));

    // Assert
    assert!(observed.eq(ranked.into_iter().map(|(id, score)| (id, score.to_bits()))));
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    for (scale, rows, limit, order) in CASES {
        let case = case("vector_top_k_order", scale, rows, OperationUnit::Candidate)
            .parameter("dimensions", "3")
            .parameter("limit", limit.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let setup_started = Instant::now();
        let input = fixture(rows, order);
        should_match_full_sort_for_every_retained_candidate(&input, limit);
        measure_observed(runner, case, setup_started, 64, || {
            let candidates = black_box(&input).clone();
            let scored = candidates.len();
            let result = top_k(black_box(&QUERY), candidates, limit, l2_distance);
            let observation =
                Observation::from_counts(scored, result.len()).with_candidates(scored);
            black_box(result);
            observation
        });
    }
}

fn fixture(rows: usize, order: InputOrder) -> Vec<(String, Vec<f32>)> {
    let permutation = (0..rows).map(|index| (index * 137 + 21) % rows);
    let rank = match order {
        InputOrder::Shuffled | InputOrder::Ties => permutation.collect(),
        InputOrder::Ascending => (0..rows).collect(),
        InputOrder::Descending => (0..rows).rev().collect(),
        InputOrder::OrderedPrefix => {
            let suffix_end = rows - 16;
            (suffix_end..rows)
                .chain(permutation.filter(|index| *index < suffix_end))
                .collect::<Vec<_>>()
        }
    };
    rank.into_iter()
        .map(|index| {
            let score = if matches!(order, InputOrder::Ties) {
                scalar(index % 8)
            } else {
                scalar(index)
            };
            (format!("candidate-{index:04}"), vec![score, 0.0, 0.0])
        })
        .collect()
}
