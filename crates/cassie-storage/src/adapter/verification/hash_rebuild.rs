//! Eager hash rebuilding and its terminal debt-publication disposition.

use std::collections::BTreeSet;

#[cfg(feature = "replay-benchmark-observation")]
use crate::adapter::native_metrics::HashCommitStage;

use super::storage::{
    delete_keys_from_tx, write_range_hash_record_to_tx, write_ranges, write_root_hash_record_to_tx,
    write_row_hash_record_to_tx,
};
use super::{
    build_range_hash_records, build_root_hash_record, check_projection_output_failure_point,
    compute_row_hash_record, CassieError, Midge, ProjectionOutputFailurePoint, RootHashRecord,
    RowHashRecord, PROJECTION_OUTPUT_WRITE_BATCH_SIZE,
};

const EAGER_HASH_REBUILD_ROW_LIMIT: u64 = 512;

#[derive(Clone, Copy)]
pub(in crate::adapter) struct BufferedSqlHashFinish {
    pub(in crate::adapter) relation: u64,
    pub(in crate::adapter) debt_generation: Option<u64>,
}

#[derive(Clone, Copy)]
pub(in crate::adapter) enum HashDebtCleanup {
    Separate,
    Unmatched,
    Staged,
}

pub(in crate::adapter) enum HashRefreshError {
    RecordFailure(CassieError),
    PreserveDebt(CassieError),
}

impl From<CassieError> for HashRefreshError {
    fn from(error: CassieError) -> Self {
        Self::RecordFailure(error)
    }
}

impl From<HashRefreshError> for CassieError {
    fn from(failure: HashRefreshError) -> Self {
        match failure {
            HashRefreshError::RecordFailure(error) | HashRefreshError::PreserveDebt(error) => error,
        }
    }
}

impl Midge {
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn rebuild_projection_hashes(
        &self,
        collection: &str,
    ) -> Result<RootHashRecord, CassieError> {
        self.rebuild_projection_hashes_with_finish(collection, None)
            .map(|(root, _)| root)
            .map_err(CassieError::from)
    }

    #[cfg(test)]
    pub(in crate::adapter) fn rebuild_projection_hashes_inner(
        &self,
        collection: &str,
        replayable_relation: Option<u64>,
    ) -> Result<RootHashRecord, CassieError> {
        let finish = replayable_relation.map(|relation| BufferedSqlHashFinish {
            relation,
            debt_generation: None,
        });
        self.rebuild_projection_hashes_with_finish(collection, finish)
            .map(|(root, _)| root)
            .map_err(CassieError::from)
    }

    fn rebuild_projection_hashes_with_finish(
        &self,
        collection: &str,
        finish: Option<BufferedSqlHashFinish>,
    ) -> Result<(RootHashRecord, HashDebtCleanup), HashRefreshError> {
        let collection = self.canonical_collection_name(collection);
        let write_gate = self.collection_write_gate(&collection);
        let _write_guard = write_gate.lock();
        let row_schema = self.row_schema(&collection)?;
        if finish.is_some_and(|finish| finish.relation != row_schema.relation_id) {
            return Err(CassieError::Execution(
                "projection relation changed before hash rebuild".to_owned(),
            )
            .into());
        }
        let generation = self.collection_generation(&collection)?;
        let documents = self.scan_documents(&collection)?;
        let mut live_ids = BTreeSet::new();
        let mut records = Vec::with_capacity(documents.len());
        for document in documents {
            live_ids.insert(document.id.clone());
            records.push(compute_row_hash_record(
                &collection,
                &collection,
                None,
                &row_schema,
                &document.id,
                &document.payload,
            ));
        }
        records.sort_by_key(|record| record.row_id.clone());

        let ranges =
            build_range_hash_records(&collection, None, row_schema.schema_version, &records);
        let root = build_root_hash_record(
            &collection,
            None,
            row_schema.schema_version,
            generation,
            &records,
            &ranges,
        );

        let existing =
            self.raw_scan_prefix_for_collection(&collection, &Self::row_hash_prefix(&collection))?;
        let mut obsolete_keys = Vec::new();
        for (key, value) in existing {
            let Ok(record) = serde_json::from_slice::<RowHashRecord>(&value) else {
                continue;
            };
            if !live_ids.contains(&record.row_id) {
                obsolete_keys.push(key);
            }
        }
        obsolete_keys.extend(
            self.raw_scan_prefix_for_collection(
                &collection,
                &Self::range_hash_prefix(&collection),
            )?
            .into_iter()
            .map(|(key, _)| key),
        );

        // These publications are derived and rebuilt from rows. Each uses the
        // WAL-backed buffered policy; neither root nor metadata publication
        // promises that an acknowledged write survived a crash.
        let intermediate = self.write_options_buffered();
        self.delete_root_and_obsolete_hashes(&collection, &obsolete_keys, intermediate)?;
        for range in write_ranges(records.len(), PROJECTION_OUTPUT_WRITE_BATCH_SIZE) {
            let mut tx = self.begin_data_rw_tx_for(&collection)?;
            #[cfg(feature = "replay-benchmark-observation")]
            tx.observe_hash_commit_stage(self, HashCommitStage::RowBatch);
            for record in &records[range] {
                write_row_hash_record_to_tx(&mut tx, record)?;
            }
            tx.commit(intermediate).map_err(CassieError::from)?;
        }
        check_projection_output_failure_point(ProjectionOutputFailurePoint::AfterRowBatches)?;
        for range in write_ranges(ranges.len(), PROJECTION_OUTPUT_WRITE_BATCH_SIZE) {
            let mut tx = self.begin_data_rw_tx_for(&collection)?;
            #[cfg(feature = "replay-benchmark-observation")]
            tx.observe_hash_commit_stage(self, HashCommitStage::RangeBatch);
            for record in &ranges[range] {
                write_range_hash_record_to_tx(&mut tx, record)?;
            }
            tx.commit(intermediate).map_err(CassieError::from)?;
        }
        // Publish the root and metadata after all derived batches are visible.
        let cleanup = if let Some(finish) = finish {
            self.publish_replayable_root_and_metadata(
                &collection,
                finish,
                &records,
                &ranges,
                &root,
            )?
        } else {
            let mut tx = self.begin_data_rw_tx_for(&collection)?;
            #[cfg(feature = "replay-benchmark-observation")]
            tx.observe_hash_commit_stage(self, HashCommitStage::LegacyRoot);
            write_root_hash_record_to_tx(&mut tx, &root)?;
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)?;
            self.update_projection_hash_metadata(&collection, &records, &ranges, &root)?;
            HashDebtCleanup::Separate
        };
        Ok((root, cleanup))
    }

    fn delete_root_and_obsolete_hashes(
        &self,
        collection: &str,
        obsolete_keys: &[Vec<u8>],
        options: cntryl_midge::WriteOptions,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        #[cfg(feature = "replay-benchmark-observation")]
        tx.observe_hash_commit_stage(self, HashCommitStage::RootInvalidation);
        tx.delete(Self::root_hash_key(collection))
            .map_err(CassieError::from)?;
        tx.commit(options).map_err(CassieError::from)?;

        for keys in obsolete_keys.chunks(PROJECTION_OUTPUT_WRITE_BATCH_SIZE) {
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            #[cfg(feature = "replay-benchmark-observation")]
            tx.observe_hash_commit_stage(self, HashCommitStage::ObsoleteDelete);
            delete_keys_from_tx(&mut tx, keys)?;
            tx.commit(options).map_err(CassieError::from)?;
        }
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn refresh_projection_hashes_after_write(
        &self,
        collection: &str,
        row_delta: i64,
    ) -> Result<(), CassieError> {
        self.refresh_projection_hashes_after_write_inner(collection, row_delta, None)
            .map(|_| ())
            .map_err(CassieError::from)
    }

    pub(in crate::adapter) fn refresh_projection_hashes_after_write_inner(
        &self,
        collection: &str,
        row_delta: i64,
        finish: Option<BufferedSqlHashFinish>,
    ) -> Result<HashDebtCleanup, HashRefreshError> {
        let metadata = self.projection_metadata(collection)?;
        let current_rows = metadata
            .as_ref()
            .map_or_default(|metadata| {
                i64::try_from(metadata.hashes.rows.row_count).unwrap_or(i64::MAX)
            })
            .saturating_add(row_delta)
            .max(0)
            .unsigned_abs();
        if current_rows <= EAGER_HASH_REBUILD_ROW_LIMIT {
            return self
                .rebuild_projection_hashes_with_finish(collection, finish)
                .map(|(_, cleanup)| cleanup);
        }
        self.mark_projection_hashes_stale(collection, current_rows)?;
        Ok(HashDebtCleanup::Separate)
    }
}
