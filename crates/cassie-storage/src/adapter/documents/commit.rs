use std::collections::BTreeMap;
use std::time::Duration;

use super::super::{CassieError, Midge};
use super::{DocumentWriteBatchOptions, DocumentWriteBatchReport, PreparedDocumentWriteBatches};
use crate::adapter::fulltext_retrieval::{FulltextCommitChanges, FulltextWriteTally};
use crate::adapter::maintenance::check_fulltext_maintenance_failure_point;
use crate::adapter::vector_indexes::{VectorBatchWork, VectorFieldWrites};
use crate::adapter::verification::CommittedHashes;
use crate::adapter::StorageRetryKind;

impl Midge {
    /// Maintains each full-text index of a changed collection, or records
    /// durable debt when the maintenance failpoint is armed.
    fn maintain_fulltext_indexes_in_tx(
        &self,
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        indexes: &[crate::catalog::IndexMeta],
        generation: u64,
        report: Option<&DocumentWriteBatchReport>,
        deferred_rebuilds: &mut Vec<(String, crate::catalog::IndexMeta, u64)>,
    ) -> Result<Vec<FulltextWriteTally>, CassieError> {
        let mut tallies = Vec::new();
        for index in indexes {
            if check_fulltext_maintenance_failure_point().is_err() {
                Self::record_fulltext_maintenance_debt_in_tx(
                    tx,
                    collection,
                    &index.name,
                    generation,
                )?;
            } else {
                let (tally, deferred) = self.maintain_fulltext_index_in_tx(
                    tx,
                    collection,
                    index,
                    generation,
                    &FulltextCommitChanges {
                        changed_ids: report.map_or(&[][..], |report| report.changed_ids.as_slice()),
                        row_delta: report.map_or(0, |report| report.row_delta),
                    },
                )?;
                if deferred {
                    deferred_rebuilds.push((collection.to_string(), index.clone(), generation));
                } else {
                    tallies.push(tally);
                }
            }
        }
        Ok(tallies)
    }

    /// Records a durable commit's maintenance tallies, then rebuilds the indexes
    /// the commit unpublished because they were too large to rebuild inside it.
    fn publish_fulltext_maintenance(
        &self,
        tallies: &[FulltextWriteTally],
        deferred_rebuilds: &[(String, crate::catalog::IndexMeta, u64)],
    ) {
        for tally in tallies {
            self.fulltext_maintenance_metrics.record(tally);
        }
        for (collection, index, generation) in deferred_rebuilds {
            self.repair_fulltext_maintenance_debt(collection, index, *generation);
        }
    }

    fn stamp_vector_generations_in_tx(
        &self,
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        generation: u64,
        writes: Option<&Vec<VectorFieldWrites>>,
    ) -> Result<(), CassieError> {
        if let Some(writes) = writes.filter(|fields| !fields.is_empty()) {
            let row_schema = self.row_schema(collection)?;
            Self::stamp_normalized_vectors_generation_in_tx(tx, &row_schema, generation, writes)?;
        }
        self.stamp_vector_index_states_generation_in_tx(tx, collection, generation)
    }

    /// Test boundary at which index maintenance is staged but not committed.
    fn pause_before_index_publication(vector: &VectorBatchWork, fulltext_changed: bool) {
        use super::super::schema_write_control::{
            pause_before_schema_write_commit, SchemaWritePausePoint,
        };
        if vector
            .writes_by_collection
            .values()
            .any(|fields| !fields.is_empty())
        {
            pause_before_schema_write_commit(SchemaWritePausePoint::VectorIndexPublication);
        }
        if fulltext_changed {
            pause_before_schema_write_commit(SchemaWritePausePoint::FulltextPostingPublication);
        }
    }

    pub(super) fn finish_document_write_batches(
        &self,
        options: &DocumentWriteBatchOptions,
        mut tx: crate::adapter::AdapterTransaction,
        prepared: PreparedDocumentWriteBatches,
        epoch_write: parking_lot::ReentrantMutexGuard<'_, ()>,
    ) -> Result<BTreeMap<String, DocumentWriteBatchReport>, CassieError> {
        let PreparedDocumentWriteBatches {
            mut reports,
            changed_collections,
            vector,
            fulltext_indexes_by_collection,
            column_indexed,
            mut committed_hashes,
        } = prepared;
        let mut generations = BTreeMap::new();
        let mut fulltext_tallies = Vec::<FulltextWriteTally>::new();
        let mut deferred_fulltext_rebuilds = Vec::new();
        for (collection, hash_only_candidate) in &changed_collections {
            let report = reports.get(collection);
            let generation = Self::increment_collection_generation_in_tx(&mut tx, collection)?;
            self.stamp_vector_generations_in_tx(
                &mut tx,
                collection,
                generation,
                vector.writes_by_collection.get(collection),
            )?;
            let trusted_hash_only_debt = Self::record_row_write_debt_in_tx(
                &mut tx,
                collection,
                generation,
                report.map(|report| report.row_delta),
                report.map(|report| report.changed_ids.as_slice()),
                (column_indexed.contains(collection), options.commit),
            )?;
            let hash_only_post_commit = trusted_hash_only_debt
                && *hash_only_candidate
                && Self::fence_other_derived_debt_absence(&mut tx, collection)?;
            if options.record_rollup_maintenance_debt {
                Self::record_rollup_maintenance_debt_in_tx(&mut tx, collection, generation)?;
            }
            if options.record_materialized_projection_maintenance_debt {
                Self::record_materialized_projection_maintenance_debt_in_tx(
                    &mut tx, collection, generation,
                )?;
            }
            if let Some(indexes) = fulltext_indexes_by_collection.get(collection) {
                fulltext_tallies.extend(self.maintain_fulltext_indexes_in_tx(
                    &mut tx,
                    collection,
                    indexes,
                    generation,
                    report,
                    &mut deferred_fulltext_rebuilds,
                )?);
            }
            self.stage_written_hashes(
                options,
                &mut tx,
                (collection, generation, report),
                committed_hashes.remove(collection),
            )?;
            generations.insert(collection.clone(), (generation, hash_only_post_commit));
        }
        let epoch = if changed_collections.is_empty() {
            None
        } else {
            Some(Self::increment_data_epoch_in_tx(&mut tx)?)
        };
        let native_buffered_commit = Self::commit_prepared_document_writes(
            tx,
            options,
            &vector,
            !fulltext_tallies.is_empty(),
        )?;
        drop(epoch_write);
        self.publish_fulltext_maintenance(&fulltext_tallies, &deferred_fulltext_rebuilds);
        self.publish_vector_maintenance(&vector.maintenance);
        let mut sorted_changed_collections = changed_collections;
        sorted_changed_collections.sort();

        for (collection, _) in &sorted_changed_collections {
            let Some(report) = reports.get_mut(collection) else {
                if options.replay.is_some() {
                    return Err(CassieError::from(cntryl_midge::MidgeError::OutcomeUnknown(
                        format!("replay committed but write report for '{collection}' is missing"),
                    )));
                }
                return Err(CassieError::Execution(format!(
                    "missing write report for collection '{collection}'"
                )));
            };
            report.data_epoch = epoch;
            if let Some(&(generation, hash_only_post_commit)) = generations.get(collection) {
                report.collection_generation = Some(generation);
                report.hash_only_post_commit = hash_only_post_commit;
            }
            report.native_buffered_commit = native_buffered_commit;
            report.stats.batch_flushes = report.stats.batch_flushes.saturating_add(1);
        }

        if options.refresh_after_commit {
            for (collection, _) in sorted_changed_collections {
                if let Some(report) = reports.get(&collection) {
                    self.finish_batch_maintenance(&collection, generations[&collection].0, report);
                }
            }
        }

        Ok(reports)
    }

    /// Without this, one more commit after the one of the rows publishes the
    /// hashes.
    fn stage_written_hashes(
        &self,
        options: &DocumentWriteBatchOptions,
        tx: &mut crate::adapter::AdapterTransaction,
        (collection, generation, report): (&str, u64, Option<&DocumentWriteBatchReport>),
        committed: Option<CommittedHashes>,
    ) -> Result<(), CassieError> {
        if !options.publishes_hashes() || !tx.publishes_natively() {
            return Ok(());
        }
        let changed_ids = report.map_or(&[][..], |report| report.changed_ids.as_slice());
        let owns_metadata = options.replay.is_some();
        self.stage_hashes_with_rows(
            tx,
            (collection, generation),
            changed_ids,
            committed,
            owns_metadata,
        )
    }

    fn commit_prepared_document_writes(
        mut tx: crate::adapter::AdapterTransaction,
        options: &DocumentWriteBatchOptions,
        vector: &VectorBatchWork,
        fulltext_changed: bool,
    ) -> Result<bool, CassieError> {
        if let Some((key, value)) = &options.publication_marker {
            tx.put(key.clone(), value.clone(), None)
                .map_err(CassieError::from)?;
        }
        options.stage_additional_data_writes(&mut tx)?;
        if let Err(error) = super::super::check_document_write_storage_failure_injection() {
            tx.rollback().map_err(CassieError::from)?;
            return Err(error);
        }
        if options.replay.is_some() {
            super::super::schema_write_control::pause_before_schema_write_commit(
                super::super::schema_write_control::SchemaWritePausePoint::ProjectionReplayMetadataCommit,
            );
        }
        Self::pause_before_index_publication(vector, fulltext_changed);
        let native_buffered_commit =
            tx.publishes_natively() && options.commit == cntryl_midge::WriteOptions::buffered();
        tx.commit(options.commit).map_err(CassieError::from)?;
        Ok(native_buffered_commit)
    }

    /// Time-series index entries, bucket counts and the manifest are maintained
    /// inside the write transaction itself, so no post-commit full-index rebuild
    /// runs here. That rebuild rescanned the whole relation after every batch.
    fn finish_batch_maintenance(
        &self,
        collection: &str,
        generation: u64,
        report: &DocumentWriteBatchReport,
    ) {
        let _ = self.complete_column_batch_maintenance(
            collection,
            generation,
            Some(report.changed_ids.as_slice()),
        );
        let _ = if report.native_buffered_commit {
            // The commit has removed the root, so one more can publish all hashes.
            self.complete_acknowledged_hash_maintenance(
                collection,
                generation,
                report.row_delta,
                report.relation_id,
            )
        } else {
            self.complete_projection_hash_maintenance(collection, generation, report.row_delta)
        };
    }
}

const DOCUMENT_WRITE_BATCH_ATTEMPTS: u32 = 400;
/// Memory storage flushes nothing, so only a reader that lets go of
/// superseded rows can make room.
const FULL_MEMORY_ATTEMPTS: u32 = 4;
const WRITE_CONFLICT_ATTEMPTS: u32 = 8;
const WRITE_STALL_BACKOFF_STEP: Duration = Duration::from_millis(5);
const WRITE_STALL_MAX_DELAY: Duration = Duration::from_millis(250);

impl Midge {
    /// How long to wait before a write that failed with `error` is tried
    /// again.
    ///
    /// # Errors
    /// Returns the error to report when trying again cannot help.
    pub(in crate::adapter) fn document_write_retry(
        &self,
        error: CassieError,
        attempts: u32,
    ) -> Result<Duration, CassieError> {
        let error = self.memory_write_error(error, attempts);
        document_write_retry_delay(&error, attempts).ok_or(error)
    }

    /// A short stall may clear when readers release memory. An in-memory
    /// store has no backing storage to flush into after persistent stalls.
    pub(in crate::adapter) fn memory_write_error(
        &self,
        error: CassieError,
        attempts: u32,
    ) -> CassieError {
        if !self.uses_memory_storage()
            || attempts < FULL_MEMORY_ATTEMPTS
            || error.storage_retry_kind() != Some(StorageRetryKind::WriteStall)
        {
            return error;
        }
        let memory = self.native_memory_configuration();
        // The automatic memtable size is a third of the budget, about the
        // most that starts. Only one set well below it can grow alone.
        let (setting, now) = if memory.flush_threshold < memory.total / 4 {
            ("CASSIE_STORAGE_MEMTABLE_SIZE_BYTES", memory.flush_threshold)
        } else {
            ("CASSIE_STORAGE_MEMORY_BUDGET_BYTES", memory.total)
        };
        CassieError::ResourceLimit(format!(
            "memory storage is full: its rows and indexes reached {} bytes; raise {setting} \
             (now {now}) or use local storage",
            memory.flush_threshold.saturating_mul(2)
        ))
    }
}

/// Returns how long to wait before retrying a failed document write batch, or
/// `None` when the failure must be returned to the caller.
///
/// Write conflicts retry immediately against fresh state. Write stalls are
/// storage backpressure, so retries back off linearly to let flushes and
/// compaction catch up. A fenced writer is not retried: fencing means another
/// writer now owns the lease epoch, and retrying in-process cannot regain it and
/// risks acting as a stale leader. Unknown commit outcomes are terminal and
/// require reconciliation after recovery before the caller considers a retry.
pub(in crate::adapter) fn document_write_retry_delay(
    error: &CassieError,
    attempts: u32,
) -> Option<Duration> {
    match error.storage_retry_kind()? {
        StorageRetryKind::WriteConflict => {
            (attempts < WRITE_CONFLICT_ATTEMPTS).then_some(Duration::ZERO)
        }
        StorageRetryKind::WriteStall => (attempts < DOCUMENT_WRITE_BATCH_ATTEMPTS).then(|| {
            WRITE_STALL_BACKOFF_STEP
                .saturating_mul(attempts)
                .min(WRITE_STALL_MAX_DELAY)
        }),
        StorageRetryKind::Fenced | StorageRetryKind::Unavailable => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        document_write_retry_delay, Duration, DOCUMENT_WRITE_BATCH_ATTEMPTS,
        WRITE_CONFLICT_ATTEMPTS,
    };
    use crate::adapter::CassieError;

    #[test]
    fn should_keep_a_write_stall_retry_window_long_enough_for_flush_recovery() {
        // Arrange
        let error = CassieError::from(cntryl_midge::MidgeError::WriteStall(
            cntryl_midge::WriteStall::new(
                cntryl_midge::WriteStallReason::MemtableMemory,
                "flush in progress".to_owned(),
            ),
        ));

        // Act
        let delay = document_write_retry_delay(&error, 100);

        // Assert
        assert_eq!(delay, Some(Duration::from_millis(250)));
    }

    #[test]
    fn should_retry_a_write_conflict_immediately() {
        // Arrange
        let error = CassieError::from(cntryl_midge::MidgeError::WriteConflict(
            "overlap".to_string(),
        ));

        // Act
        let delay = document_write_retry_delay(&error, 1);

        // Assert
        assert_eq!(delay, Some(Duration::ZERO));
    }

    #[test]
    fn should_stop_retrying_a_write_conflict_after_the_conflict_attempt_limit() {
        // Arrange
        let error = CassieError::from(cntryl_midge::MidgeError::WriteConflict(
            "overlap".to_string(),
        ));

        // Act
        let delay = document_write_retry_delay(&error, WRITE_CONFLICT_ATTEMPTS);

        // Assert
        assert_eq!(delay, None);
    }

    #[test]
    fn should_back_off_linearly_before_retrying_a_write_stall() {
        // Arrange
        let error = CassieError::from(cntryl_midge::MidgeError::WriteStall(
            cntryl_midge::WriteStall::new(
                cntryl_midge::WriteStallReason::MemtableMemory,
                "full".to_owned(),
            ),
        ));

        // Act
        let delay = document_write_retry_delay(&error, 3);

        // Assert
        assert_eq!(delay, Some(Duration::from_millis(15)));
    }

    #[test]
    fn should_not_retry_a_fenced_writer() {
        // Arrange
        let error = CassieError::from(cntryl_midge::MidgeError::Fenced("stale".to_string()));

        // Act
        let delay = document_write_retry_delay(&error, 1);

        // Assert
        assert_eq!(delay, None);
    }

    #[test]
    fn should_stop_retrying_after_the_attempt_limit() {
        // Arrange
        let error = CassieError::from(cntryl_midge::MidgeError::WriteStall(
            cntryl_midge::WriteStall::new(
                cntryl_midge::WriteStallReason::MemtableMemory,
                "full".to_owned(),
            ),
        ));

        // Act
        let delay = document_write_retry_delay(&error, DOCUMENT_WRITE_BATCH_ATTEMPTS);

        // Assert
        assert_eq!(delay, None);
    }
}

#[cfg(test)]
mod outcome_tests {
    use super::document_write_retry_delay;
    use crate::adapter::CassieError;

    #[test]
    fn should_not_retry_an_unknown_commit_given_conflict_text_when_write_retry_is_considered() {
        // Arrange
        let error = CassieError::from(cntryl_midge::MidgeError::OutcomeUnknown(
            "write conflict while confirming publication".to_owned(),
        ));
        // Act
        let delay = document_write_retry_delay(&error, 1);
        // Assert
        assert_eq!(delay, None);
    }
}
