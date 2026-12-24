//! Makes normalized vectors usable after a start without rewriting the ones
//! that are published.
//!
//! Every row write maintains the vectors of a published index, and publishing
//! writes the generation floor last. So an index with a floor is left alone and
//! none of its rows are read. One without a floor did not finish its build.

use super::bounded_write::SIDECAR_TX_BYTE_BUDGET;
use super::ivfflat::visit_source_vectors;
use super::{
    encode_normalized_vector, retry_bulk_write_stall, vector_batch_size, CassieError, Midge, Query,
    VectorIndexRecord,
};
use crate::adapter::{key_encoding, StorageRequestContext};

type SidecarRecord = (Vec<u8>, Vec<u8>);

impl Midge {
    /// Publishes the normalized vectors of `index` unless they are published
    /// already, reading the rows in bounded batches. An index that lost every
    /// vector is published again too.
    ///
    /// # Errors
    ///
    /// Returns an error when a row or a vector cannot be read or written, or
    /// the request controls refuse the work.
    pub fn restore_normalized_vectors_for_index(
        &self,
        index: &VectorIndexRecord,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        let (relation_id, field_id) = self.vector_storage_ids(&index.collection, &index.field)?;
        let write_gate = self.collection_write_gate(&index.collection);
        let _write_guard = write_gate.lock();
        if self.has_published_vectors(&index.collection, relation_id, field_id)? {
            return Ok(());
        }
        let generation = self.collection_generation(&index.collection)?;
        let mut batch = Vec::new();
        let mut batch_bytes = 0_usize;
        visit_source_vectors(self, index, controls, |mut record| {
            record.built_generation = generation;
            let key = Self::normalized_vector_key(relation_id, field_id, &record.id);
            let value = encode_normalized_vector(&record)?;
            batch_bytes = batch_bytes.saturating_add(key.len() + value.len());
            batch.push((key, value));
            if batch.len() >= vector_batch_size() || batch_bytes >= SIDECAR_TX_BYTE_BUDGET {
                self.write_changed_records(&index.collection, &std::mem::take(&mut batch))?;
                batch_bytes = 0;
            }
            Ok(true)
        })?;
        self.write_changed_records(&index.collection, &batch)?;
        self.delete_vectors_of_missing_rows(index, (relation_id, field_id), generation)?;
        // Written last, so that an interrupted rebuild runs again.
        let floor = Self::normalized_generation_floor_record(relation_id, field_id, generation);
        self.write_changed_records(&index.collection, &[floor])
    }

    fn has_published_vectors(
        &self,
        collection: &str,
        relation_id: u64,
        field_id: u32,
    ) -> Result<bool, CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        if Self::normalized_generation_floor(&tx, relation_id, field_id)?.is_none() {
            return Ok(false);
        }
        let prefix = Self::normalized_vector_prefix(relation_id, field_id);
        let mut records = tx
            .scan(&Query::new().prefix(prefix.into()))
            .map_err(CassieError::from)?;
        let first = records.next().transpose().map_err(CassieError::from)?;
        Ok(first.is_some())
    }

    fn write_changed_records(
        &self,
        collection: &str,
        records: &[SidecarRecord],
    ) -> Result<(), CassieError> {
        if records.is_empty() {
            return Ok(());
        }
        retry_bulk_write_stall(|| {
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            for (key, value) in records {
                let stored = tx.get(key).map_err(CassieError::from)?;
                if stored.as_deref() != Some(value.as_slice()) {
                    tx.put(key.clone(), value.clone(), None)
                        .map_err(CassieError::from)?;
                }
            }
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)
        })
    }

    /// Deletes the vectors that the rebuild did not stamp with `generation`.
    fn delete_vectors_of_missing_rows(
        &self,
        index: &VectorIndexRecord,
        (relation_id, field_id): (u64, u32),
        generation: u64,
    ) -> Result<(), CassieError> {
        let prefix = Self::normalized_vector_prefix(relation_id, field_id);
        let tx = self.begin_data_readonly_tx_for(&index.collection)?;
        let mut stale = Vec::new();
        for entry in tx
            .scan(&Query::new().prefix(prefix.clone().into()))
            .map_err(CassieError::from)?
        {
            let (key, raw) = entry.map_err(CassieError::from)?;
            let rebuilt = key_encoding::utf8_suffix_after_prefix(&key, &prefix).is_some_and(|id| {
                super::codec::decode_normalized_vector(&raw, &index.collection, &index.field, &id)
                    .is_ok_and(|record| record.built_generation == generation)
            });
            if !rebuilt {
                stale.push(key.to_vec());
            }
            if stale.len() >= vector_batch_size() {
                self.delete_records(&index.collection, &std::mem::take(&mut stale))?;
            }
        }
        self.delete_records(&index.collection, &stale)
    }

    fn delete_records(&self, collection: &str, keys: &[Vec<u8>]) -> Result<(), CassieError> {
        if keys.is_empty() {
            return Ok(());
        }
        retry_bulk_write_stall(|| {
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            for key in keys {
                tx.delete(key.clone()).map_err(CassieError::from)?;
            }
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)
        })
    }
}
