use std::{collections::BTreeMap, hint::black_box, time::Instant};

use cassie_bench_support::stress;
use cassie_executor::join::merge_plan::{next_step, MergeStep};

use super::subsystem_case;

#[derive(Debug, Default, PartialEq, Eq)]
struct Totals {
    calls: usize,
    left_only: usize,
    right_only: usize,
    matches: usize,
}

fn should_follow_sorted_key_groups(left: &[usize], right: &[usize]) {
    // Arrange
    let mut groups = BTreeMap::<usize, (usize, usize)>::new();
    for key in left {
        groups.entry(*key).or_default().0 += 1;
    }
    for key in right {
        groups.entry(*key).or_default().1 += 1;
    }
    let expected = groups
        .into_values()
        .fold(Totals::default(), |mut counts, (l, r)| {
            match (l, r) {
                (_, 0) => counts.left_only += l,
                (0, _) => counts.right_only += r,
                _ => counts.matches += l * r,
            }
            counts
        });

    // Act
    let actual = walk(left, right);
    let reversed = walk(right, left);

    // Assert
    assert_eq!(actual.left_only, expected.left_only);
    assert_eq!(actual.right_only, expected.right_only);
    assert_eq!(actual.matches, expected.matches);
    assert_eq!(reversed.left_only, expected.right_only);
    assert_eq!(reversed.right_only, expected.left_only);
    assert_eq!(reversed.matches, expected.matches);
}

fn walk(left: &[usize], right: &[usize]) -> Totals {
    let mut counts = Totals::default();
    let (mut l, mut r) = (0, 0);
    while l < left.len() && r < right.len() {
        counts.calls += 1;
        match next_step(left, l, right, r, |key| key) {
            MergeStep::LeftOnly { end } => {
                counts.left_only += end - l;
                l = end;
            }
            MergeStep::RightOnly { end } => {
                counts.right_only += end - r;
                r = end;
            }
            MergeStep::Matched {
                left_end,
                right_end,
            } => {
                counts.matches += (left_end - l) * (right_end - r);
                l = left_end;
                r = right_end;
            }
        }
    }
    counts.left_only += left.len() - l;
    counts.right_only += right.len() - r;
    counts
}

pub(super) fn measure(runner: &mut stress::CassieStressRunner) {
    for (scale, len, skewed, invocations) in [
        ("256-interleaved", 256, false, 64),
        ("2048-skewed", 2_048, true, 8),
    ] {
        let case = subsystem_case("executor_merge_walk", scale, len);
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let side = len / 2;
        let (left, right) = if skewed {
            ((0..side).collect(), vec![side - 1; side])
        } else {
            (
                (0..side).map(|index| 2 * (index / 2)).collect::<Vec<_>>(),
                (0..side).map(|index| 3 * (index / 2)).collect::<Vec<_>>(),
            )
        };
        should_follow_sorted_key_groups(&left, &right);
        let first = walk(&left, &right);
        if skewed {
            assert_eq!(
                first,
                Totals {
                    calls: side,
                    left_only: side - 1,
                    right_only: 0,
                    matches: side,
                }
            );
        }
        let mut reverse = false;
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                started.elapsed().as_nanos().max(1).to_string(),
            )
            .parameter("merge_calls_per_walk", first.calls.to_string())
            .parameter("match_pairs_per_walk", first.matches.to_string())
            .parameter("operations_per_invocation", "1"),
            invocations,
            || {
                reverse = !reverse;
                let (left, right) = if reverse {
                    (&right, &left)
                } else {
                    (&left, &right)
                };
                black_box(walk(black_box(left), black_box(right)));
                1
            },
        );
    }
}
