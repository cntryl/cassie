//! The sorted merge walk: which key run to advance next.

/// The next action of a sorted merge over two key sequences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeStep {
    /// The left run `[left_index, end)` has no partner on the right.
    LeftOnly {
        /// Exclusive end of the left run.
        end: usize,
    },
    /// The right run `[right_index, end)` has no partner on the left.
    RightOnly {
        /// Exclusive end of the right run.
        end: usize,
    },
    /// Both runs carry the same key and must be matched against each other.
    Matched {
        /// Exclusive end of the left run.
        left_end: usize,
        /// Exclusive end of the right run.
        right_end: usize,
    },
}

/// Plans the next merge step from the current cursors.
///
/// `key` must project a stable sort key for each entry. The number and order
/// of calls to `key` are unspecified. Both cursors must index inside their
/// slices, and both slices must be sorted by key.
///
/// # Panics
///
/// Panics when a cursor is outside its slice.
#[must_use]
pub fn next_step<T, K: Ord>(
    left: &[T],
    left_index: usize,
    right: &[T],
    right_index: usize,
    key: impl Fn(&T) -> &K,
) -> MergeStep {
    let left_key = key(&left[left_index]);
    let right_key = key(&right[right_index]);
    match left_key.cmp(right_key) {
        std::cmp::Ordering::Less => MergeStep::LeftOnly {
            end: run_end(left, left_index, left_key, &key),
        },
        std::cmp::Ordering::Greater => MergeStep::RightOnly {
            end: run_end(right, right_index, right_key, &key),
        },
        std::cmp::Ordering::Equal => MergeStep::Matched {
            left_end: run_end(left, left_index, left_key, &key),
            right_end: run_end(right, right_index, right_key, &key),
        },
    }
}

/// Returns the exclusive end of the run of keys equal to the key at `start`.
fn run_end<T, K: PartialEq>(
    entries: &[T],
    start: usize,
    current: &K,
    key: &impl Fn(&T) -> &K,
) -> usize {
    let mut end = start + 1;
    while end < entries.len() && key(&entries[end]) == current {
        end += 1;
    }
    end
}

#[cfg(test)]
mod tests {
    use super::{next_step, MergeStep};

    #[test]
    fn should_advance_the_smaller_left_run_first() {
        // Arrange
        let left = [1, 1, 3];
        let right = [2, 2];

        // Act
        let step = next_step(&left, 0, &right, 0, |key| key);

        // Assert
        assert_eq!(step, MergeStep::LeftOnly { end: 2 });
    }

    #[test]
    fn should_advance_the_smaller_right_run_first() {
        // Arrange
        let left = [2];
        let right = [1, 1, 1, 4];

        // Act
        let step = next_step(&left, 0, &right, 0, |key| key);

        // Assert
        assert_eq!(step, MergeStep::RightOnly { end: 3 });
    }

    #[test]
    fn should_match_equal_runs_on_both_sides() {
        // Arrange
        let left = [5, 5, 6];
        let right = [5, 7, 7];

        // Act
        let step = next_step(&left, 0, &right, 0, |key| key);

        // Assert
        assert_eq!(
            step,
            MergeStep::Matched {
                left_end: 2,
                right_end: 1
            }
        );
    }

    #[test]
    fn should_measure_runs_from_the_cursor_not_the_slice_start() {
        // Arrange
        let left = [1, 2, 2, 2];
        let right = [2, 2, 3];

        // Act
        let step = next_step(&left, 1, &right, 0, |key| key);

        // Assert
        assert_eq!(
            step,
            MergeStep::Matched {
                left_end: 4,
                right_end: 2
            }
        );
    }

    #[test]
    fn should_read_only_the_current_key_of_each_stationary_run() {
        fn count_stationary<'a>(entry: &'a (i32, bool), calls: &std::cell::Cell<usize>) -> &'a i32 {
            if entry.1 {
                calls.set(calls.get() + 1);
            }
            &entry.0
        }

        // Arrange
        let smaller = [(1, false), (1, false), (3, false)];
        let larger = [(2, true), (2, true), (2, true), (2, true), (4, true)];
        let stationary_calls = std::cell::Cell::new(0);

        // Act
        let left = next_step(&smaller, 1, &larger, 1, |entry| {
            count_stationary(entry, &stationary_calls)
        });
        let left_step_calls = stationary_calls.replace(0);
        let right = next_step(&larger, 1, &smaller, 1, |entry| {
            count_stationary(entry, &stationary_calls)
        });

        // Assert
        assert_eq!(left, MergeStep::LeftOnly { end: 2 });
        assert_eq!(right, MergeStep::RightOnly { end: 2 });
        assert_eq!(left_step_calls, 1);
        assert_eq!(stationary_calls.get(), 1);
    }

    #[test]
    fn should_match_equal_nullable_keys_from_inside_both_runs() {
        // Arrange
        let left = [None, None, Some(1)];
        let right = [None, None, None, Some(2)];

        // Act
        let step = next_step(&left, 1, &right, 2, |key| key);

        // Assert
        assert_eq!(
            step,
            MergeStep::Matched {
                left_end: 2,
                right_end: 3,
            }
        );
    }

    #[test]
    fn should_reject_either_out_of_bounds_cursor() {
        // Arrange
        let left = [1, 3];
        let right = [2, 4];

        for (left_index, right_index) in [(left.len(), 0), (0, right.len())] {
            // Act
            let result = std::panic::catch_unwind(|| {
                next_step(&left, left_index, &right, right_index, |key| key)
            });

            // Assert
            assert!(result.is_err());
        }
    }
}
