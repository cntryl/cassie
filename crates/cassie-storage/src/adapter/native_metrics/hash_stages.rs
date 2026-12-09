//! Fixed-size, benchmark-only attribution for projection hash transactions.

use cntryl_midge::{DurabilityFrontiersSnapshot, EngineMetrics, MidgeError};
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

#[derive(Clone, Copy)]
pub(in crate::adapter) enum HashCommitStage {
    RootInvalidation,
    ObsoleteDelete,
    RowBatch,
    RangeBatch,
    Terminal,
    LegacyRoot,
    LegacyMetadata,
    StaleMetadata,
    DebtClear,
    DebtFailure,
}

impl HashCommitStage {
    const LABELS: [&'static str; 10] = [
        "root_invalidation",
        "obsolete_delete",
        "row_batch",
        "range_batch",
        "terminal",
        "legacy_root",
        "legacy_metadata",
        "stale_metadata",
        "debt_clear",
        "debt_failure",
    ];
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HashCommitStages([HashCommitStageTotals; HashCommitStage::LABELS.len()]);

impl HashCommitStages {
    pub(super) fn record(
        &mut self,
        stage: HashCommitStage,
        sample: HashCommitSample,
        result: &Result<u64, MidgeError>,
    ) {
        self.0[stage as usize].record(sample, result);
    }

    /// Accumulate one worker's fixed stage totals.
    #[doc(hidden)]
    pub fn merge(&mut self, worker: &Self) {
        for (total, observed) in self.0.iter_mut().zip(&worker.0) {
            total.merge(observed);
        }
    }
}

impl Serialize for HashCommitStages {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        for (label, stage) in HashCommitStage::LABELS.iter().zip(&self.0) {
            if stage.attempted != 0 {
                map.serialize_entry(label, stage)?;
            }
        }
        map.end()
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
struct HashCommitStageTotals {
    attempted: u64,
    succeeded: u64,
    failed: u64,
    outcome_unknown: u64,
    elapsed_ns: u64,
    local_frontier_advanced_attempts: u64,
    local_frontier_advanced_elapsed_ns: u64,
    commit_sequence_ahead_attempts: u64,
    #[serde(flatten)]
    geometry: HashStageGeometry,
}

impl HashCommitStageTotals {
    fn record(&mut self, sample: HashCommitSample, result: &Result<u64, MidgeError>) {
        self.attempted = self.attempted.saturating_add(1);
        match result {
            Ok(sequence) => {
                self.succeeded = self.succeeded.saturating_add(1);
                if *sequence > sample.after.current_sequence {
                    self.commit_sequence_ahead_attempts =
                        self.commit_sequence_ahead_attempts.saturating_add(1);
                }
            }
            Err(MidgeError::OutcomeUnknown(_)) => {
                self.outcome_unknown = self.outcome_unknown.saturating_add(1);
            }
            Err(_) => self.failed = self.failed.saturating_add(1),
        }
        self.elapsed_ns = self.elapsed_ns.saturating_add(sample.elapsed_ns);
        if sample.after.wal_local_durable_seq > sample.before {
            self.local_frontier_advanced_attempts =
                self.local_frontier_advanced_attempts.saturating_add(1);
            self.local_frontier_advanced_elapsed_ns = self
                .local_frontier_advanced_elapsed_ns
                .saturating_add(sample.elapsed_ns);
        }
        self.geometry.merge(&sample.geometry);
    }

    fn merge(&mut self, worker: &Self) {
        self.attempted = self.attempted.saturating_add(worker.attempted);
        self.succeeded = self.succeeded.saturating_add(worker.succeeded);
        self.failed = self.failed.saturating_add(worker.failed);
        self.outcome_unknown = self.outcome_unknown.saturating_add(worker.outcome_unknown);
        self.elapsed_ns = self.elapsed_ns.saturating_add(worker.elapsed_ns);
        self.local_frontier_advanced_attempts = self
            .local_frontier_advanced_attempts
            .saturating_add(worker.local_frontier_advanced_attempts);
        self.local_frontier_advanced_elapsed_ns = self
            .local_frontier_advanced_elapsed_ns
            .saturating_add(worker.local_frontier_advanced_elapsed_ns);
        self.commit_sequence_ahead_attempts = self
            .commit_sequence_ahead_attempts
            .saturating_add(worker.commit_sequence_ahead_attempts);
        self.geometry.merge(&worker.geometry);
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
struct HashStageGeometry {
    staged_operations: u64,
    staged_key_bytes: u64,
    staged_value_bytes: u64,
}

impl HashStageGeometry {
    fn merge(&mut self, other: &Self) {
        self.staged_operations = self
            .staged_operations
            .saturating_add(other.staged_operations);
        self.staged_key_bytes = self.staged_key_bytes.saturating_add(other.staged_key_bytes);
        self.staged_value_bytes = self
            .staged_value_bytes
            .saturating_add(other.staged_value_bytes);
    }
}

pub(super) struct HashCommitSample {
    elapsed_ns: u64,
    before: u64,
    after: DurabilityFrontiersSnapshot,
    geometry: HashStageGeometry,
}

pub(in crate::adapter) struct HashCommitProbe {
    stage: HashCommitStage,
    geometry: HashStageGeometry,
    metrics: EngineMetrics,
}

impl HashCommitProbe {
    pub(in crate::adapter) fn new(stage: HashCommitStage, metrics: EngineMetrics) -> Self {
        Self {
            stage,
            geometry: HashStageGeometry::default(),
            metrics,
        }
    }

    pub(in crate::adapter) fn record_staged(&mut self, key_bytes: usize, value_bytes: usize) {
        self.geometry.merge(&HashStageGeometry {
            staged_operations: 1,
            staged_key_bytes: u64::try_from(key_bytes).unwrap_or(u64::MAX),
            staged_value_bytes: u64::try_from(value_bytes).unwrap_or(u64::MAX),
        });
    }

    pub(super) fn local_frontier(&self) -> u64 {
        self.metrics
            .get_durability_frontiers()
            .wal_local_durable_seq
    }

    pub(super) fn sample(
        &self,
        before: u64,
        elapsed_ns: u64,
    ) -> (HashCommitStage, HashCommitSample) {
        (
            self.stage,
            HashCommitSample {
                elapsed_ns,
                before,
                after: self.metrics.get_durability_frontiers(),
                geometry: self.geometry,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cntryl_midge::{DurabilityFrontiersSnapshot, MidgeError};

    #[test]
    fn should_classify_hash_stage_outcomes_against_the_published_frontier() {
        // Arrange
        let stage = HashCommitStage::Terminal;
        let mut first = HashCommitStages::default();
        let mut later = HashCommitStages::default();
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
        first.record(stage, sample(35, 5, 7, 8), &Ok(8));
        first.record(stage, sample(13, 7, 7, 8), &Ok(9));
        later.record(
            stage,
            sample(5, 7, 7, 9),
            &Err(MidgeError::WriteConflict("conflict".into())),
        );
        later.record(
            stage,
            sample(11, 7, 10, 10),
            &Err(MidgeError::OutcomeUnknown("uncertain".into())),
        );
        first.merge(&later);

        // Assert
        let totals = &first.0[stage as usize];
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
