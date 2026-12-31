//! Publishes the hashes of a table in the transaction that writes its rows.

use super::hash_rebuild::{ComputedHashes, EAGER_HASH_REBUILD_ROW_LIMIT};
use super::storage::{
    write_range_hash_record_to_tx, write_root_hash_record_to_tx, write_row_hash_record_to_tx,
};
use super::{AdapterTransaction, CassieError, Midge, Query, PROJECTION_OUTPUT_WRITE_BATCH_SIZE};
use crate::adapter::maintenance::{ObservedHashDebt, PROJECTION_HASH_ARTIFACT};
use crate::adapter::transactions::{AdapterMutationError, ExpectedStorageValue, ProjectionPut};
use crate::adapter::{collect_scan, is_projection_hash_maintenance_failure_point_set};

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

impl Midge {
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
        collection: &str,
        generation: u64,
        owns_metadata: bool,
    ) -> Result<(), CassieError> {
        let Ok(Some(prepared)) = self.prepare_hashes_with_rows(tx, collection, generation) else {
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
        collection: &str,
        generation: u64,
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
            if !Self::deferred_hash_rows_fit(tx, collection, &row_schema)? {
                return Ok(None);
            }
            let documents = self.scan_documents_from_tx(tx, collection, &row_schema)?;
            if u64::try_from(documents.len()).ok() != Some(row_count) {
                return Ok(None);
            }
            // A small table can still own many hashes of deleted rows.
            let limit = PROJECTION_OUTPUT_WRITE_BATCH_SIZE + 1;
            let scan = |prefix: Vec<u8>| {
                let query = Query::new().prefix(prefix.into()).limit(limit);
                collect_scan(tx.scan(&query).map_err(CassieError::from)?)
            };
            let stored_rows = scan(Self::row_hash_prefix(collection))?;
            let stored_ranges = scan(Self::range_hash_prefix(collection))?;
            if stored_rows.len() + stored_ranges.len() >= limit {
                return Ok(None);
            }
            let hashes =
                ComputedHashes::from_documents(collection, &row_schema, generation, documents);
            let changes = self.hash_changes(collection, &hashes, stored_rows, stored_ranges);
            if changes.len() >= limit {
                return Ok(None);
            }
            for record in &changes.rows {
                write_row_hash_record_to_tx(&mut writes, record)?;
            }
            for record in &changes.ranges {
                write_range_hash_record_to_tx(&mut writes, record)?;
            }
            write_root_hash_record_to_tx(&mut writes, &hashes.root)?;
            Self::populate_projection_hash_metadata(
                &mut metadata,
                &hashes.rows,
                &hashes.ranges,
                &hashes.root,
            );
            let obsolete = changes.obsolete_keys.into_iter().map(|key| (key, None));
            writes.0.extend(obsolete);
        }
        Self::save_projection_metadata_to_tx(&mut writes, &metadata)?;
        let marker = Self::maintenance_debt_key(collection, PROJECTION_HASH_ARTIFACT);
        writes.0.push((marker, None));
        Ok(Some(PreparedHashes {
            metadata: (metadata_key, raw_metadata.to_vec()),
            writes,
        }))
    }
}
