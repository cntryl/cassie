//! HNSW graphs that an earlier version linked by other rules.
//!
//! Their format has not changed, but rows can be out of reach in them. No query uses them.

use super::codec::decode_vector_index_state;
use super::{CassieError, Midge, VectorIndexRecord};
use crate::embeddings::VectorIndexType;
use crate::vector::hnsw::HNSW_GRAPH_VERSION;

impl Midge {
    /// Rebuilds each graph of an earlier version from the rows of its table. If that fails, the
    /// log names the index, and searches read all rows until a write or the next start replaces it.
    ///
    /// # Errors
    /// Returns an error when the definitions or states of the indexes cannot be read.
    pub fn rebuild_outdated_hnsw_graphs(&self) -> Result<(), CassieError> {
        for index in self.list_vector_index_definitions_canonical()? {
            if !self.has_outdated_graph(&index)? {
                continue;
            }
            let write_gate = self.collection_write_gate(&index.collection);
            let _write_guard = write_gate.lock();
            match self.rebuild_hnsw_index_for_repair(&index.collection, &index.field) {
                Ok(()) => tracing::info!(
                    table = %index.collection,
                    column = %index.field,
                    "rebuilt an HNSW graph of an earlier version"
                ),
                Err(error) => tracing::warn!(
                    table = %index.collection,
                    column = %index.field,
                    %error,
                    "an HNSW graph of an earlier version is not in use; drop and create the index again"
                ),
            }
        }
        Ok(())
    }

    fn has_outdated_graph(&self, index: &VectorIndexRecord) -> Result<bool, CassieError> {
        if index.metadata.index_type != VectorIndexType::Hnsw {
            return Ok(false);
        }
        let (relation_id, field_id) = self.vector_storage_ids(&index.collection, &index.field)?;
        let state = self
            .begin_data_readonly_tx_for(&index.collection)?
            .get(&Self::vector_index_state_key(relation_id, field_id))
            .map_err(CassieError::from)?;
        Ok(state
            .and_then(|raw| decode_vector_index_state(&raw).ok())
            .and_then(|state| state.hnsw_graph)
            .is_some_and(|graph| graph.version < HNSW_GRAPH_VERSION))
    }
}
