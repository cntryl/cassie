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
/// `key` projects the sort key of an entry. Both cursors must index inside
/// their slices, and both slices must be sorted by key.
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
    let left_end = run_end(left, left_index, &key);
    let right_end = run_end(right, right_index, &key);
    match key(&left[left_index]).cmp(key(&right[right_index])) {
        std::cmp::Ordering::Less => MergeStep::LeftOnly { end: left_end },
        std::cmp::Ordering::Greater => MergeStep::RightOnly { end: right_end },
        std::cmp::Ordering::Equal => MergeStep::Matched {
            left_end,
            right_end,
        },
    }
}

/// Returns the exclusive end of the run of keys equal to the key at `start`.
fn run_end<T, K: PartialEq>(entries: &[T], start: usize, key: &impl Fn(&T) -> &K) -> usize {
    let current = key(&entries[start]);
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
}
