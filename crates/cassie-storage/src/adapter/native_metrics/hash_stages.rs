#[cfg(test)]
mod tests {
    use super::*;
    use cntryl_midge::{DurabilityFrontiersSnapshot, MidgeError};

    #[test]
    fn should_classify_hash_stage_outcomes_against_the_published_frontier() {
        // Arrange
        let mut totals = HashCommitStageTotals::default();
        let sample = |elapsed_ns, before, after, published| HashCommitSample {
            elapsed_ns,
            before,
            after: DurabilityFrontiersSnapshot {
                current_sequence: published,
                wal_local_durable_seq: after,
                wal_cloud_durable_seq: 0,
            },
            geometry: HashStageGeometry {
                staged_operations: 1,
                staged_key_bytes: 3,
                staged_value_bytes: 4,
            },
        };

        // Act
        totals.record(sample(35, 5, 7, 8), &Ok(8));
        totals.record(sample(13, 7, 7, 8), &Ok(9));
        totals.record(
            sample(5, 7, 7, 9),
            &Err(MidgeError::WriteConflict("conflict".into())),
        );
        totals.record(
            sample(11, 7, 10, 10),
            &Err(MidgeError::OutcomeUnknown("uncertain".into())),
        );

        // Assert
        assert_eq!(totals.attempted, 4);
        assert_eq!(totals.succeeded, 2);
        assert_eq!(totals.failed, 1);
        assert_eq!(totals.outcome_unknown, 1);
        assert_eq!(totals.elapsed_ns, 64);
        assert_eq!(totals.local_frontier_advanced_attempts, 2);
        assert_eq!(totals.local_frontier_advanced_elapsed_ns, 46);
        assert_eq!(totals.commit_sequence_ahead_attempts, 1);
        assert_eq!(totals.geometry.staged_operations, 4);
        assert_eq!(totals.geometry.staged_key_bytes, 12);
        assert_eq!(totals.geometry.staged_value_bytes, 16);
    }
}
