//! Rebuilds the stored hashes of a table for a repair statement.
//!
//! Rows and stored hashes are read side by side, one row at a time. Changed
//! hashes are stored in bounded batches, and only the hashes of the ranges stay
//! in memory. The first batch waits until the root is gone, and the new root is
//! published last, so a repair that stops halfway leaves a table without a root.
//! Verification reports that as a failure.

use std::collections::HashSet;

#[cfg(feature = "replay-benchmark-observation")]
use crate::adapter::native_metrics::HashCommitStage;
use crate::adapter::{
    NativePublicationControlScope, QueryMemoryReservation, StorageRequestContext,
};

use super::hash_check::{row_hash_bytes, FinishedHashes, RootOfRows};
use super::hash_metadata::{HashChanges, HashPublication};
use super::hash_rebuild::{is_same_range_hash, is_same_row_hash, HashDebtCleanup};
use super::storage::{
    delete_keys_from_tx, write_range_hash_record_to_tx, write_row_hash_record_to_tx,
};
use super::{
    check_projection_output_failure_point, compute_row_hash_record, row_record, AdapterTransaction,
    CassieError, Midge, ProjectionOutputFailurePoint, Query, RootHashRecord, RowHashRecord,
    PROJECTION_OUTPUT_WRITE_BATCH_SIZE,
};

/// A row hash as it is stored. `record` is `None` when it is not readable.
struct StoredRowHash {
    key: Vec<u8>,
    row_id: String,
    record: Option<RowHashRecord>,
}

fn next_stored(
    collection: &str,
    scan: &mut cntryl_midge::ScanIterator<'_>,
) -> Result<Option<StoredRowHash>, CassieError> {
    for entry in scan {
        let (key, value) = entry.map_err(CassieError::from)?;
        if let Some(row_id) = row_record::row_id(collection, &key) {
            return Ok(Some(StoredRowHash {
                row_id: row_id.to_owned(),
                record: row_record::decode(collection, row_id, &value),
                key: key.to_vec(),
            }));
        }
    }
    Ok(None)
}

/// The changes that wait for the next batch.
struct PendingChanges<'a> {
    midge: &'a Midge,
    collection: &'a str,
    controls: &'a StorageRequestContext<'a>,
    root_is_gone: bool,
    rows: Vec<RowHashRecord>,
    obsolete_keys: Vec<Vec<u8>>,
    memory: QueryMemoryReservation,
}

impl PendingChanges<'_> {
    fn store(&mut self, row: RowHashRecord) -> Result<(), CassieError> {
        self.memory.try_grow(row_hash_bytes(&row))?;
        self.rows.push(row);
        self.flush_full_batch()
    }

    fn remove(&mut self, key: Vec<u8>) -> Result<(), CassieError> {
        self.memory
            .try_grow(key.capacity() + std::mem::size_of::<Vec<u8>>())?;
        self.obsolete_keys.push(key);
        self.flush_full_batch()
    }

    fn flush_full_batch(&mut self) -> Result<(), CassieError> {
        if self.rows.len() + self.obsolete_keys.len() < PROJECTION_OUTPUT_WRITE_BATCH_SIZE {
            return Ok(());
        }
        self.flush()
    }

    fn flush(&mut self) -> Result<(), CassieError> {
        if self.rows.is_empty() && self.obsolete_keys.is_empty() {
            return Ok(());
        }
        self.controls.check_interruption()?;
        self.retire_root()?;
        let mut tx = self.midge.begin_hash_stage_tx(
            self.collection,
            #[cfg(feature = "replay-benchmark-observation")]
            HashCommitStage::RowBatch,
        )?;
        delete_keys_from_tx(&mut tx, &self.obsolete_keys)?;
        for row in &self.rows {
            write_row_hash_record_to_tx(&mut tx, row)?;
        }
        tx.commit(self.midge.write_options_buffered())
            .map_err(CassieError::from)?;
        self.rows.clear();
        self.obsolete_keys.clear();
        self.memory.shrink_to(0);
        Ok(())
    }

    /// Removes the root, and states in the metadata that it is stale.
    fn retire_root(&mut self) -> Result<(), CassieError> {
        if self.root_is_gone {
            return Ok(());
        }
        let mut tx = self.midge.begin_hash_stage_tx(
            self.collection,
            #[cfg(feature = "replay-benchmark-observation")]
            HashCommitStage::RootInvalidation,
        )?;
        tx.delete(Midge::root_hash_key(self.collection))
            .map_err(CassieError::from)?;
        if let Some(mut metadata) = Midge::load_projection_metadata_from_tx(&tx, self.collection)? {
            let row_count = metadata.hashes.rows.row_count;
            Midge::populate_stale_projection_hash_metadata(&mut metadata, row_count);
            Midge::save_projection_metadata_to_tx(&mut tx, &metadata)?;
        }
        tx.commit(self.midge.write_options_buffered())
            .map_err(CassieError::from)?;
        self.root_is_gone = true;
        Ok(())
    }
}

impl Midge {
    /// Rebuilds the hashes for a repair statement, within its memory budget.
    ///
    /// # Errors
    ///
    /// Returns an error when the repair fails, is canceled or does not fit the
    /// budget. The table then has its old hashes or no root.
    pub fn repair_projection_hashes(
        &self,
        collection: &str,
    ) -> Result<RootHashRecord, CassieError> {
        let collection = self.canonical_collection_name(collection);
        self.with_collection_gates_interruptible(
            std::slice::from_ref(&collection),
            NativePublicationControlScope::check_current,
            || self.repair_gated_hashes(&collection),
        )
    }

    /// The caller holds the write gate of `collection`.
    fn repair_gated_hashes(&self, collection: &str) -> Result<RootHashRecord, CassieError> {
        let finish = self.counted_hash_finish(collection)?;
        let FinishedHashes { root, .. } = self.repair_hash_contents(collection)?;
        if let Some(finish) = &finish {
            let publication = HashPublication::Eager {
                root: &root,
                changes: &HashChanges::default(),
            };
            let cleanup = self.publish_buffered_hashes(collection, finish, publication)?;
            if let Some(cleanup) = cleanup {
                if let (HashDebtCleanup::Separate, Some(debt)) = (cleanup, &finish.debt) {
                    self.clear_counted_hash_debt(collection, debt)?;
                }
                return Ok(root);
            }
        }
        self.publish_legacy_hash_root(collection, &root)?;
        self.update_projection_hash_metadata(collection, &root)?;
        if let Some(debt) = finish.and_then(|finish| finish.debt) {
            self.clear_counted_hash_debt(collection, &debt)?;
        }
        Ok(root)
    }

    /// Stores the hashes of all rows and ranges, and returns the root, which
    /// the caller publishes. No root is stored by then.
    fn repair_hash_contents(&self, collection: &str) -> Result<FinishedHashes, CassieError> {
        let row_schema = self.row_schema(collection)?;
        let generation = self.collection_generation(collection)?;
        let controls = Self::build_controls();
        let keep_current = self.keeps_current_hashes();
        let mut hashes = RootOfRows::new(collection, row_schema.schema_version, &controls)?;
        let mut changes = PendingChanges {
            midge: self,
            collection,
            controls: &controls,
            root_is_gone: false,
            rows: Vec::new(),
            obsolete_keys: Vec::new(),
            memory: controls.reserve_query_memory(0)?,
        };

        let tx = self.begin_data_readonly_tx_for(collection)?;
        let mut scan = tx
            .scan(&Query::new().prefix(Self::row_hash_prefix(collection).into()))
            .map_err(CassieError::from)?;
        let mut stored = next_stored(collection, &mut scan)?;
        self.visit_table_rows(collection, |row| {
            while let Some(orphan) = stored.take_if(|stored| stored.row_id < row.id) {
                changes.remove(orphan.key)?;
                stored = next_stored(collection, &mut scan)?;
            }
            let computed = compute_row_hash_record(
                collection,
                collection,
                None,
                &row_schema,
                &row.id,
                &row.payload,
            );
            let current = stored.take_if(|stored| stored.row_id == row.id);
            if current.is_some() {
                stored = next_stored(collection, &mut scan)?;
            }
            let is_current = keep_current
                && current
                    .and_then(|stored| stored.record)
                    .is_some_and(|record| is_same_row_hash(&record, &computed));
            if !is_current {
                changes.store(computed.clone())?;
            }
            hashes.push(computed)
        })?;
        while let Some(orphan) = stored.take() {
            changes.remove(orphan.key)?;
            stored = next_stored(collection, &mut scan)?;
        }
        changes.flush()?;
        check_projection_output_failure_point(ProjectionOutputFailurePoint::AfterRowBatches)?;

        let hashes = hashes.finish(generation)?;
        changes.retire_root()?;
        self.repair_range_hashes(collection, &tx, &hashes, &mut changes)?;
        Ok(hashes)
    }

    /// Stores the changed hashes of the ranges and removes those of ranges that
    /// no longer exist. `stored` is a snapshot from before the repair.
    fn repair_range_hashes(
        &self,
        collection: &str,
        stored: &AdapterTransaction,
        hashes: &FinishedHashes,
        changes: &mut PendingChanges<'_>,
    ) -> Result<(), CassieError> {
        let keep_current = self.keeps_current_hashes();
        for ranges in hashes.ranges.chunks(PROJECTION_OUTPUT_WRITE_BATCH_SIZE) {
            changes.controls.check_interruption()?;
            let mut tx = self.begin_hash_stage_tx(
                collection,
                #[cfg(feature = "replay-benchmark-observation")]
                HashCommitStage::RangeBatch,
            )?;
            for range in ranges {
                let value = stored
                    .get(&Self::range_hash_key(collection, range.range_id))
                    .map_err(CassieError::from)?;
                let is_current =
                    keep_current && value.is_some_and(|value| is_same_range_hash(&value, range));
                if !is_current {
                    write_range_hash_record_to_tx(&mut tx, range)?;
                }
            }
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)?;
        }

        let mut memory = changes.controls.reserve_query_memory(0)?;
        let mut live = HashSet::new();
        for range in &hashes.ranges {
            let key = Self::range_hash_key(collection, range.range_id);
            memory.try_grow(key.capacity() + 2 * std::mem::size_of::<Vec<u8>>())?;
            live.insert(key);
        }
        let scan = stored
            .scan(&Query::new().prefix(Self::range_hash_prefix(collection).into()))
            .map_err(CassieError::from)?;
        for entry in scan {
            let (key, _) = entry.map_err(CassieError::from)?;
            if !live.contains(key.as_ref()) {
                changes.remove(key.to_vec())?;
            }
        }
        changes.flush()
    }
}

#[cfg(test)]
#[path = "hash_repair_tests.rs"]
mod tests;
