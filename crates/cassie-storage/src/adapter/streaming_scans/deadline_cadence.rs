//! When a scan of heap rows reads the clock for its deadline.
use cassie_runtime::request::DEADLINE_CHECK_LANES;

/// Large rows can need one download each, so their bytes count as well.
const BYTES: usize = 64 * 1024;

/// What a scan has read since its last deadline check.
#[derive(Default)]
pub(super) struct DeadlineCadence {
    entries: usize,
    bytes: usize,
    started: bool,
}

impl DeadlineCadence {
    /// Whether the deadline has to be checked before the next entry. The first
    /// entry of a page always needs it.
    pub(super) fn due(&mut self) -> bool {
        let due = !self.started || self.entries >= DEADLINE_CHECK_LANES || self.bytes >= BYTES;
        if due {
            *self = Self {
                started: true,
                ..Self::default()
            };
        }
        due
    }

    pub(super) fn read(&mut self, bytes: usize) {
        self.entries += 1;
        self.bytes = self.bytes.saturating_add(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::{DeadlineCadence, BYTES, DEADLINE_CHECK_LANES};

    /// Refs #2768.
    #[test]
    fn should_check_the_deadline_after_many_rows_or_many_bytes() {
        // Arrange
        let sizes = [0, 100, BYTES / 4, BYTES, usize::MAX];

        // Act
        let checks = sizes.map(|size| {
            let mut cadence = DeadlineCadence::default();
            (0..=DEADLINE_CHECK_LANES)
                .filter(|_| {
                    let due = cadence.due();
                    cadence.read(size);
                    due
                })
                .count()
        });

        // Assert
        let every = DEADLINE_CHECK_LANES + 1;
        assert_eq!(checks, [2, 2, 65, every, every]);
    }
}
