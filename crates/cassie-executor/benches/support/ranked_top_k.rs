use std::{collections::BinaryHeap, hint::black_box, time::Instant};

use cassie_bench_support::stress;
use cassie_executor::retrieval::ranked_candidate::{push_top_k, RankedCandidate};

use super::subsystem_case;

const ROWS: usize = 2_048;
const TOP_N: usize = 32;

fn should_retain_exact_candidates_with_total_order_ties(source: &[RankedCandidate]) {
    // Arrange
    let mut expected = source.to_vec();
    expected.sort_by(|left, right| {
        left.sort_value
            .total_cmp(&right.sort_value)
            .then_with(|| left.id.cmp(&right.id))
    });
    expected.truncate(TOP_N);

    // Act
    let actual = top_k(source);

    // Assert
    assert_eq!(actual, expected);
    assert_eq!(actual.len(), TOP_N);
    assert!(actual[..4]
        .iter()
        .all(|candidate| candidate.sort_value.to_bits() == (-0.0_f64).to_bits()));
    assert!(actual
        .iter()
        .any(|candidate| candidate.sort_value.is_sign_negative()));
    assert!(actual
        .iter()
        .any(|candidate| candidate.sort_value.is_sign_positive()));
}

fn top_k(source: &[RankedCandidate]) -> Vec<RankedCandidate> {
    let mut top = BinaryHeap::with_capacity(TOP_N);
    for candidate in source {
        push_top_k(&mut top, TOP_N, candidate.clone());
    }
    top.into_sorted_vec()
}

pub(super) fn measure(runner: &mut stress::CassieStressRunner) {
    let case = subsystem_case("executor_ranked_top_k", "2048-ties", ROWS);
    if runner.is_enabled(&case) {
        let started = Instant::now();
        let source = (0..ROWS)
            .map(|index| {
                let identity = ROWS - index;
                let sort_value = match identity % 512 {
                    0 => -0.0,
                    1 => 0.0,
                    _ => f64::from(u16::try_from(identity % 37 + 1).expect("small score")),
                };
                RankedCandidate {
                    sort_value,
                    score: f64::from(u16::try_from(index).expect("fixture index fits")) / 4.0,
                    id: format!("document-{identity:04}"),
                }
            })
            .collect::<Vec<_>>();
        should_retain_exact_candidates_with_total_order_ties(&source);
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                started.elapsed().as_nanos().max(1).to_string(),
            )
            .parameter("top_needed", TOP_N.to_string())
            .parameter("operations_per_invocation", "1"),
            16,
            || {
                black_box(top_k(black_box(&source)));
                1
            },
        );
    }
}
