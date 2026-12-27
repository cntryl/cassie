//! Eager hash rebuilding and its terminal debt-publication disposition.

use std::collections::{BTreeSet, HashMap};

#[cfg(feature = "replay-benchmark-observation")]
use crate::adapter::native_metrics::HashCommitStage;

use super::hash_metadata::HashChanges;
use super::storage::{
    delete_keys_from_tx, write_range_hash_record_to_tx, write_row_hash_record_to_tx,
};
use super::{
    build_range_hash_records, build_root_hash_record, check_projection_output_failure_point,
    compute_row_hash_record, row_record, CassieError, Midge, ProjectionOutputFailurePoint,
    RangeHashRecord, RootHashRecord, RowHashRecord, PROJECTION_OUTPUT_WRITE_BATCH_SIZE,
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

/// Whether both records state the same hash, whenever each was computed.
fn is_same_row_hash(stored: &RowHashRecord, computed: &RowHashRecord) -> bool {
    *stored
        == RowHashRecord {
            computed_ms: stored.computed_ms,
            ..computed.clone()
        }
}

/// Whether the stored bytes state the same hash as `computed`, whenever each
/// was computed.
fn is_same_range_hash(stored: &[u8], computed: &RangeHashRecord) -> bool {
    serde_json::from_slice::<RangeHashRecord>(stored).is_ok_and(|record| {
        serde_json::to_vec(&RangeHashRecord {
            computed_ms: record.computed_ms,
            ..computed.clone()
        })
        .is_ok_and(|expected| expected == stored)
    })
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

        let mut obsolete_keys = Vec::new();
        let rows = self.changed_row_hashes(&collection, &records, &live_ids, &mut obsolete_keys)?;
        let changed_ranges = self.changed_range_hashes(&collection, &ranges, &mut obsolete_keys)?;
        let changes = HashChanges {
            obsolete_keys,
            rows,
            ranges: changed_ranges,
        };
        let contents = (records.as_slice(), ranges.as_slice());
        if let Some(finish) = finish {
            // A write that has removed the root leaves nothing to read until this
            // one commit replaces all hashes. A root that is still there goes
            // first, so that a failure cannot leave it beside newer rows.
            if changes.len() <= PROJECTION_OUTPUT_WRITE_BATCH_SIZE
                && !self.has_stored_root(&collection)?
            {
                check_projection_output_failure_point(
                    ProjectionOutputFailurePoint::AfterRowBatches,
                )?;
                if let Some(cleanup) = self.publish_replayable_root_and_metadata(
                    &collection,
                    finish,
                    contents,
                    &root,
                    &changes,
                )? {
                    return Ok((root, cleanup));
                }
            }
        }

        self.store_hash_changes(&collection, &changes)?;
        // Publish the root and metadata after all derived batches are visible.
        if let Some(finish) = finish {
            if let Some(cleanup) = self.publish_replayable_root_and_metadata(
                &collection,
                finish,
                contents,
                &root,
                &HashChanges::default(),
            )? {
                return Ok((root, cleanup));
            }
        }
        self.publish_legacy_hash_root(&collection, &root)?;
        self.update_projection_hash_metadata(&collection, &records, &ranges, &root)?;
        Ok((root, HashDebtCleanup::Separate))
    }

    fn has_stored_root(&self, collection: &str) -> Result<bool, CassieError> {
        self.begin_data_readonly_tx_for(collection)?
            .get(&Self::root_hash_key(collection))
            .map(|root| root.is_some())
            .map_err(CassieError::from)
    }

    /// Deletes the root, then stores the changes in batches.
    ///
    /// These publications are derived and rebuilt from rows. Each uses the
    /// WAL-backed buffered policy; neither root nor metadata publication
    /// promises that an acknowledged write survived a crash.
    fn store_hash_changes(
        &self,
        collection: &str,
        changes: &HashChanges<'_>,
    ) -> Result<(), CassieError> {
        let intermediate = self.write_options_buffered();
        self.delete_root_and_obsolete_hashes(collection, &changes.obsolete_keys, intermediate)?;
        for rows in changes.rows.chunks(PROJECTION_OUTPUT_WRITE_BATCH_SIZE) {
            let mut tx = self.begin_hash_stage_tx(
                collection,
                #[cfg(feature = "replay-benchmark-observation")]
                HashCommitStage::RowBatch,
            )?;
            for record in rows {
                write_row_hash_record_to_tx(&mut tx, record)?;
            }
            tx.commit(intermediate).map_err(CassieError::from)?;
        }
        check_projection_output_failure_point(ProjectionOutputFailurePoint::AfterRowBatches)?;
        for ranges in changes.ranges.chunks(PROJECTION_OUTPUT_WRITE_BATCH_SIZE) {
            let mut tx = self.begin_hash_stage_tx(
                collection,
                #[cfg(feature = "replay-benchmark-observation")]
                HashCommitStage::RangeBatch,
            )?;
            for record in ranges {
                write_range_hash_record_to_tx(&mut tx, record)?;
            }
            tx.commit(intermediate).map_err(CassieError::from)?;
        }
        Ok(())
    }

    /// The row hashes that storage does not hold yet. Keys of rows outside
    /// `live_ids` are added to `obsolete_keys`.
    fn changed_row_hashes<'a>(
        &self,
        collection: &str,
        records: &'a [RowHashRecord],
        live_ids: &BTreeSet<String>,
        obsolete_keys: &mut Vec<Vec<u8>>,
    ) -> Result<Vec<&'a RowHashRecord>, CassieError> {
        let keep_current = self.keeps_current_hashes();
        let mut stored = HashMap::new();
        for (key, value) in
            self.raw_scan_prefix_for_collection(collection, &Self::row_hash_prefix(collection))?
        {
            let Some(row_id) = row_record::row_id(collection, &key) else {
                continue;
            };
            if !live_ids.contains(row_id) {
                obsolete_keys.push(key);
            } else if keep_current {
                if let Some(record) = row_record::decode(collection, row_id, &value) {
                    stored.insert(record.row_id.clone(), record);
                }
            }
        }
        Ok(records
            .iter()
            .filter(|record| {
                !stored
                    .get(&record.row_id)
                    .is_some_and(|stored| is_same_row_hash(stored, record))
            })
            .collect())
    }

    /// The range hashes that storage does not hold yet. Keys of ranges that
    /// no longer exist are added to `obsolete_keys`.
    fn changed_range_hashes<'a>(
        &self,
        collection: &str,
        ranges: &'a [RangeHashRecord],
        obsolete_keys: &mut Vec<Vec<u8>>,
    ) -> Result<Vec<&'a RangeHashRecord>, CassieError> {
        let keep_current = self.keeps_current_hashes();
        let mut stored = self
            .raw_scan_prefix_for_collection(collection, &Self::range_hash_prefix(collection))?
            .into_iter()
            .collect::<HashMap<_, _>>();
        let mut changed = Vec::new();
        for range in ranges {
            let value = stored.remove(&Self::range_hash_key(collection, range.range_id));
            let current =
                keep_current && value.is_some_and(|value| is_same_range_hash(&value, range));
            if !current {
                changed.push(range);
            }
        }
        obsolete_keys.extend(stored.into_keys());
        Ok(changed)
    }

    /// A staged schema change can hold newer hashes than a scan returns, so
    /// it stores every record again.
    fn keeps_current_hashes(&self) -> bool {
        !self.defers_schema_cleanup()
    }

    fn delete_root_and_obsolete_hashes(
        &self,
        collection: &str,
        obsolete_keys: &[Vec<u8>],
        options: cntryl_midge::WriteOptions,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_hash_stage_tx(
            collection,
            #[cfg(feature = "replay-benchmark-observation")]
            HashCommitStage::RootInvalidation,
        )?;
        tx.delete(Self::root_hash_key(collection))
            .map_err(CassieError::from)?;
        tx.commit(options).map_err(CassieError::from)?;

        for keys in obsolete_keys.chunks(PROJECTION_OUTPUT_WRITE_BATCH_SIZE) {
            let mut tx = self.begin_hash_stage_tx(
                collection,
                #[cfg(feature = "replay-benchmark-observation")]
                HashCommitStage::ObsoleteDelete,
            )?;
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

#[cfg(test)]
#[path = "hash_rebuild_tests.rs"]
mod tests;
