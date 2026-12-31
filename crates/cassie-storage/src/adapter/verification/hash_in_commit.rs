//! Publishes the hashes of a table in the transaction that writes its rows.

use std::collections::{BTreeMap, BTreeSet};

use super::hash_rebuild::{is_same_row_hash, ComputedHashes, EAGER_HASH_REBUILD_ROW_LIMIT};
use super::storage::{
    write_range_hash_record_to_tx, write_root_hash_record_to_tx, write_row_hash_record_to_tx,
};
use super::{
    compute_row_hash_record, has_hash_debt, AdapterTransaction, CassieError, Midge, Query,
    RowHashRecord, RowSchema, PROJECTION_OUTPUT_WRITE_BATCH_SIZE,
};
use crate::adapter::maintenance::{ObservedHashDebt, PROJECTION_HASH_ARTIFACT};
use crate::adapter::transactions::{AdapterMutationError, ExpectedStorageValue, ProjectionPut};
use crate::adapter::{
    collect_scan, is_projection_hash_maintenance_failure_point_set, RawStorageEntry,
};

#[cfg(test)]
thread_local! {
    /// The rows that were read back while the write transaction was open.
    pub(super) static ROWS_READ_IN_TRANSACTION: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The tables that were read and hashed ahead of a write.
    pub(super) static TABLES_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The writes that publish the hash state of a table, collected before the
/// first of them is staged.
#[derive(Default)]
struct HashWrites(Vec<(Vec<u8>, Option<Vec<u8>>)>);

impl ProjectionPut for HashWrites {
    fn put_projection_value(
        &mut self,
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<(), AdapterMutationError> {
        self.0.push((key, Some(value)));
        Ok(())
    }
}

struct PreparedHashes {
    /// The projection metadata that the writes replace.
    metadata: (Vec<u8>, Vec<u8>),
    writes: HashWrites,
}

/// The hashes of a small table before a write, read before the transaction of
/// the write. That transaction keeps the other writers of the database out, so
/// only the written rows are read and hashed in it.
pub(in crate::adapter) struct CommittedHashes {
    generation: u64,
    schema: (u64, u32),
    is_column_store: bool,
    rows: BTreeMap<String, RowHashRecord>,
    /// The rows whose stored hash is missing or does not match.
    unstored: BTreeSet<String>,
    /// The keys of stored hashes without a row.
    obsolete: BTreeSet<Vec<u8>>,
    stored_ranges: Vec<RawStorageEntry>,
}

impl Midge {
    /// Reads and hashes the committed rows of `collection`. Returns `None` for a
    /// table that is too large, or whose hashes only the work after the commit
    /// can bring up to date. The caller holds the write gate of the collection.
    pub(in crate::adapter) fn committed_hashes(&self, collection: &str) -> Option<CommittedHashes> {
        if is_projection_hash_maintenance_failure_point_set() {
            return None;
        }
        self.read_committed_hashes(collection).ok().flatten()
    }

    fn read_committed_hashes(
        &self,
        collection: &str,
    ) -> Result<Option<CommittedHashes>, CassieError> {
        #[cfg(test)]
        TABLES_READ.set(TABLES_READ.get() + 1);
        let tx = self.begin_data_readonly_tx_for(collection)?;
        let (Some(metadata), Some(row_schema)) = (
            Self::load_projection_metadata_from_tx(&tx, collection)?,
            Self::load_row_schema_from_tx(&tx, collection)?,
        ) else {
            return Ok(None);
        };
        let row_count = metadata.hashes.rows.row_count;
        if row_count > u64::from(EAGER_HASH_REBUILD_ROW_LIMIT)
            || has_hash_debt(&tx, collection)?
            || !Self::deferred_hash_rows_fit(&tx, collection, &row_schema)?
        {
            return Ok(None);
        }
        let documents = self.scan_documents_from_tx(&tx, collection, &row_schema)?;
        if u64::try_from(documents.len()).ok() != Some(row_count) {
            return Ok(None);
        }
        // A small table can still own many hashes of deleted rows.
        let limit = PROJECTION_OUTPUT_WRITE_BATCH_SIZE;
        let scan = |prefix: Vec<u8>| {
            let query = Query::new().prefix(prefix.into()).limit(limit);
            collect_scan(tx.scan(&query).map_err(CassieError::from)?)
        };
        let stored_rows = scan(Self::row_hash_prefix(collection))?;
        let stored_ranges = scan(Self::range_hash_prefix(collection))?;
        if stored_rows.len() + stored_ranges.len() >= limit {
            return Ok(None);
        }
        let generation = Self::load_collection_generation_from_tx(&tx, collection)?;
        let is_column_store = Self::load_collection_metadata_from_tx(&tx, collection)?
            .is_some_and(|metadata| metadata.storage_mode.uses_column_store_storage());
        let hashes = ComputedHashes::from_documents(collection, &row_schema, generation, documents);
        let changes = self.hash_changes(collection, &hashes, stored_rows, Vec::new());
        let unstored = changes.rows.iter().map(|row| row.row_id.clone()).collect();
        let obsolete = changes.obsolete_keys.into_iter().collect();
        let rows = hashes.rows.into_iter().map(|row| (row.row_id.clone(), row));
        Ok(Some(CommittedHashes {
            generation,
            schema: (row_schema.relation_id, row_schema.schema_version),
            is_column_store,
            rows: rows.collect(),
            unstored,
            obsolete,
            stored_ranges,
        }))
    }

    /// Stages the hashes for the rows that `tx` has staged, and removes the
    /// marker that the same transaction has recorded for them. The marker stays,
    /// for the work after the commit, when an earlier write has left one or the
    /// hashes cannot be prepared.
    ///
    /// `owns_metadata` states that `tx` has already checked and staged the
    /// projection metadata.
    ///
    /// # Errors
    /// Returns an error when a prepared value cannot be staged.
    pub(in crate::adapter) fn stage_hashes_with_rows(
        &self,
        tx: &mut AdapterTransaction,
        (collection, generation): (&str, u64),
        changed_ids: &[String],
        committed: Option<CommittedHashes>,
        owns_metadata: bool,
    ) -> Result<(), CassieError> {
        let Ok(Some(prepared)) =
            self.prepare_hashes_with_rows(tx, (collection, generation), changed_ids, committed)
        else {
            return Ok(());
        };
        if !owns_metadata {
            let (key, value) = prepared.metadata;
            tx.assert_expected_value(key, &ExpectedStorageValue::Present(value))
                .map_err(CassieError::from)?;
        }
        for (key, value) in prepared.writes.0 {
            match value {
                Some(value) => tx.put(key, value, None).map_err(CassieError::from)?,
                None => tx.delete(key).map_err(CassieError::from)?,
            }
        }
        Ok(())
    }

    fn prepare_hashes_with_rows(
        &self,
        tx: &AdapterTransaction,
        (collection, generation): (&str, u64),
        changed_ids: &[String],
        committed: Option<CommittedHashes>,
    ) -> Result<Option<PreparedHashes>, CassieError> {
        if is_projection_hash_maintenance_failure_point_set() {
            return Ok(None);
        }
        let Some(delta) = ObservedHashDebt::read(tx, collection, generation)?
            .filter(ObservedHashDebt::is_ordinary)
            .and_then(|debt| debt.pending_delta())
        else {
            return Ok(None);
        };
        let metadata_key = Self::projection_key(collection);
        let (Some(raw_metadata), Some(mut metadata), Some(row_schema)) = (
            tx.get(&metadata_key).map_err(CassieError::from)?,
            Self::load_projection_metadata_from_tx(tx, collection)?,
            Self::load_row_schema_from_tx(tx, collection)?,
        ) else {
            return Ok(None);
        };
        self.require_projection_definition(&metadata)?;
        let Some(row_count) = metadata.hashes.rows.row_count.checked_add_signed(delta) else {
            return Ok(None);
        };

        let mut writes = HashWrites::default();
        if row_count > u64::from(EAGER_HASH_REBUILD_ROW_LIMIT) {
            Self::populate_stale_projection_hash_metadata(&mut metadata, row_count);
        } else {
            let Some(mut committed) = committed.filter(|committed| {
                committed.generation.checked_add(1) == Some(generation)
                    && committed.schema == (row_schema.relation_id, row_schema.schema_version)
            }) else {
                return Ok(None);
            };
            self.apply_written_rows(tx, collection, &row_schema, changed_ids, &mut committed)?;
            if u64::try_from(committed.rows.len()).ok() != Some(row_count) {
                return Ok(None);
            }
            let rows = committed.rows.into_values().collect();
            let hashes = ComputedHashes::from_rows(collection, &row_schema, generation, rows);
            let mut obsolete = committed.obsolete.into_iter().collect();
            let ranges = self.changed_range_hashes(
                collection,
                &hashes.ranges,
                committed.stored_ranges,
                &mut obsolete,
            );
            for record in &hashes.rows {
                if committed.unstored.contains(&record.row_id) {
                    write_row_hash_record_to_tx(&mut writes, record)?;
                }
            }
            for record in ranges {
                write_range_hash_record_to_tx(&mut writes, record)?;
            }
            write_root_hash_record_to_tx(&mut writes, &hashes.root)?;
            writes.0.extend(obsolete.into_iter().map(|key| (key, None)));
            if writes.0.len() > PROJECTION_OUTPUT_WRITE_BATCH_SIZE {
                return Ok(None);
            }
            Self::populate_projection_hash_metadata(
                &mut metadata,
                &hashes.rows,
                &hashes.ranges,
                &hashes.root,
            );
        }
        Self::save_projection_metadata_to_tx(&mut writes, &metadata)?;
        let marker = Self::maintenance_debt_key(collection, PROJECTION_HASH_ARTIFACT);
        writes.0.push((marker, None));
        Ok(Some(PreparedHashes {
            metadata: (metadata_key, raw_metadata.to_vec()),
            writes,
        }))
    }

    /// Brings the hashes up to date with the rows that `tx` has written.
    fn apply_written_rows(
        &self,
        tx: &AdapterTransaction,
        collection: &str,
        row_schema: &RowSchema,
        changed_ids: &[String],
        hashes: &mut CommittedHashes,
    ) -> Result<(), CassieError> {
        for id in changed_ids.iter().collect::<BTreeSet<_>>() {
            #[cfg(test)]
            ROWS_READ_IN_TRANSACTION.set(ROWS_READ_IN_TRANSACTION.get() + 1);
            let key = Self::row_hash_key(collection, id);
            let document =
                self.document_from_tx(tx, collection, id, row_schema, hashes.is_column_store)?;
            let Some(document) = document else {
                if hashes.rows.remove(id).is_some() {
                    hashes.obsolete.insert(key);
                }
                hashes.unstored.remove(id);
                continue;
            };
            let record = compute_row_hash_record(
                collection,
                collection,
                None,
                row_schema,
                id,
                &document.payload,
            );
            let previous = hashes.rows.insert(id.clone(), record.clone());
            if !previous.is_some_and(|previous| is_same_row_hash(&previous, &record)) {
                hashes.unstored.insert(id.clone());
            }
            hashes.obsolete.remove(&key);
        }
        Ok(())
    }
}
