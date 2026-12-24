//! Moves current vector index state on to a generation that changed no vector.

use super::codec::{decode_vector_index_state, encode_vector_index_state};
use super::incremental::HnswMaintenanceSummary;
use super::{vector_field_id, CassieError, Midge};
use crate::adapter::{key_encoding, AdapterTransaction, RawStorageEntry};

impl Midge {
    /// The writes that move the state and source summary of each vector index
    /// of `collection` that is current at `previous` on to `next`.
    pub(in crate::adapter) fn carried_vector_states(
        &self,
        tx: &AdapterTransaction,
        collection: &str,
        (previous, next): (u64, u64),
    ) -> Result<Vec<RawStorageEntry>, CassieError> {
        let indexes = Self::collection_vector_index_definitions_in_tx(tx, collection)?;
        if indexes.is_empty() {
            return Ok(Vec::new());
        }
        let row_schema = self.row_schema(collection)?;
        let mut writes = Vec::new();
        for index in indexes {
            let Ok(field_id) = vector_field_id(&row_schema, &index.field) else {
                continue;
            };
            let key = Self::vector_index_state_key(row_schema.relation_id, field_id);
            let Some(raw) = tx.get(&key).map_err(CassieError::from)? else {
                continue;
            };
            let mut state = decode_vector_index_state(&raw)?;
            if state.built_generation != previous {
                continue;
            }
            state.built_generation = next;
            writes.push((key, encode_vector_index_state(&state)?));

            let summary_key =
                key_encoding::hnsw_source_summary_key(row_schema.relation_id, field_id);
            let Some(raw) = tx.get(&summary_key).map_err(CassieError::from)? else {
                continue;
            };
            let Ok(mut summary) = serde_json::from_slice::<HnswMaintenanceSummary>(&raw) else {
                continue;
            };
            if summary.source.built_generation == previous {
                summary.source.built_generation = next;
                let value = serde_json::to_vec(&summary)
                    .map_err(|error| CassieError::Parse(error.to_string()))?;
                writes.push((summary_key, value));
            }
        }
        Ok(writes)
    }

    /// Drops the state of an index that could not be repaired, so that searches
    /// read the rows instead.
    pub(super) fn discard_vector_index_state(
        &self,
        collection: &str,
        field: &str,
    ) -> Result<(), CassieError> {
        let (relation_id, field_id) = self.vector_storage_ids(collection, field)?;
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        tx.delete(Self::vector_index_state_key(relation_id, field_id))
            .map_err(CassieError::from)?;
        tx.delete(key_encoding::hnsw_source_summary_key(relation_id, field_id))
            .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }
}
