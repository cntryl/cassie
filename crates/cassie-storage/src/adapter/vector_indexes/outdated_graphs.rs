//! HNSW graphs that an earlier version linked by other rules.
//!
//! Their format has not changed, but rows can be out of reach in them. No query uses them.

use super::codec::decode_vector_index_state;
use super::ivfflat::restart::{
    add, mult, reserve_existing_artifacts, row_bytes, visit_source_vectors,
};
use super::{CassieError, Midge, VectorIndexRecord, VectorIndexState};
use crate::adapter::{StorageRequestContext, UnrepairedIndex};
use crate::embeddings::VectorIndexType;
use crate::vector::hnsw::HNSW_GRAPH_VERSION;
use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};

impl Midge {
    /// Rebuilds each graph of an earlier version from the rows of its table. If that fails, the
    /// log names the index, and searches read all rows until a write or the next start replaces it.
    ///
    /// # Errors
    /// Returns an error when the definitions or states of the indexes cannot be read.
    pub fn rebuild_outdated_hnsw_graphs(&self) -> Result<(), CassieError> {
        let cancellation = RequestCancellation::new();
        let memory = RequestMemory::new(cassie_core::request::DEFAULT_QUERY_MEMORY_BUDGET_BYTES);
        let controls =
            StorageRequestContext::new(None, Interruption::new(None, &cancellation), &memory);
        for refused in self.reconcile_hnsw_indexes_at_startup(&controls)? {
            tracing::warn!(
                table = %refused.collection,
                index = %refused.artifact,
                reason = %refused.reason,
                "HNSW rebuild deferred"
            );
        }
        Ok(())
    }

    /// Rebuilds obsolete or interrupted HNSW publications within the startup
    /// memory budget. A refused graph remains unavailable for the next retry.
    ///
    /// # Errors
    /// Returns an error if index definitions or states cannot be read.
    pub fn reconcile_hnsw_indexes_at_startup(
        &self,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Vec<UnrepairedIndex>, CassieError> {
        let mut unrepaired = Vec::new();
        for index in self.list_vector_index_definitions_canonical()? {
            controls.check_interruption()?;
            if index.metadata.index_type != VectorIndexType::Hnsw {
                continue;
            }
            let write_gate = self.collection_write_gate(&index.collection);
            let _write_guard = write_gate.lock();
            if !self.needs_graph(&index)? {
                continue;
            }
            match self.rebuild_startup_graph(&index, controls) {
                Ok(()) => tracing::info!(
                    table = %index.collection,
                    column = %index.field,
                    "rebuilt an outdated or missing HNSW graph"
                ),
                Err(error) => {
                    controls.check_interruption()?;
                    unrepaired.push(UnrepairedIndex {
                        collection: index.collection.clone(),
                        artifact: format!("hnsw_repair:{}", index.field),
                        reason: error.to_string(),
                    });
                }
            }
        }
        Ok(unrepaired)
    }

    fn needs_graph(&self, index: &VectorIndexRecord) -> Result<bool, CassieError> {
        let (relation_id, field_id) = self.vector_storage_ids(&index.collection, &index.field)?;
        let state = self
            .begin_data_readonly_tx_for(&index.collection)?
            .get(&Self::vector_index_state_key(relation_id, field_id))
            .map_err(CassieError::from)?;
        let Some(raw) = state else {
            return Ok(true);
        };
        Ok(decode_vector_index_state(&raw)?
            .hnsw_graph
            .is_none_or(|graph| graph.version < HNSW_GRAPH_VERSION))
    }

    fn rebuild_startup_graph(
        &self,
        index: &VectorIndexRecord,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        let mut memory = controls.reserve_query_memory(1024)?;
        reserve_existing_artifacts(self, index, controls, &mut memory)?;
        let mut records = Vec::new();
        visit_source_vectors(self, index, controls, |record| {
            let estimate = row_bytes(index, record.id.len(), 0)?;
            memory.try_grow(mult(estimate, 6)?)?;
            records.try_reserve_exact(1).map_err(|error| {
                CassieError::ResourceLimit(format!("unable to retain HNSW repair source: {error}"))
            })?;
            records.push(record);
            Ok(true)
        })?;
        // Account for the dense graph, its string links and the copies that
        // overlap graph construction and bounded sidecar publication.
        let options = index.metadata.hnsw.clone().unwrap_or_default();
        let longest = records
            .iter()
            .map(|record| record.id.len())
            .max()
            .unwrap_or(0);
        let link_bytes = add(&[mult(longest, 4)?, 128])?;
        let max_links = crate::vector::hnsw::build_link_bound(&records, &options);
        memory.try_grow(mult(max_links, link_bytes)?)?;
        controls.check_interruption()?;
        let graph = Self::build_hnsw_graph_from_records(index, records.clone());
        controls.check_interruption()?;
        let state = VectorIndexState {
            built_generation: 0,
            hnsw_graph: Some(graph),
            ivfflat_training: None,
        };
        self.write_initial_vector_index_sidecars(index, &records, &state)
    }
}
