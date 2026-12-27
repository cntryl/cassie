//! Applies a large batch of changes to an HNSW graph in bounded transactions.
//!
//! The commit of such a batch takes the manifest away and records maintenance
//! debt, so searches read the rows. Afterwards the changes are applied node by
//! node, and the last transaction puts the manifest back. When this is
//! interrupted, the debt makes the next startup build the graph again.

use super::{
    graph_maintainer, update_manifest, CassieError, DeferredVectorRebuild, HnswLayerCounts,
    MaintainError, Midge, NormalizedVectorRecord, PersistedHnswManifest, VectorIndexRecord,
    VectorMaintenanceTally, INCREMENTAL_DOCUMENT_LIMIT,
};
use crate::adapter::vector_indexes::retry_bulk_write_stall;
use crate::vector::hnsw::MaintainedGraph;

/// Bytes of changed nodes after which a step ends.
const STEP_BYTES: usize = 4 * 1024 * 1024;
/// Bytes of nodes that are kept in memory between steps.
const CACHE_BYTES: usize = 64 * 1024 * 1024;
const FLUSH_INTERVAL_STEPS: usize = 10;

/// The graph as the commit found it, and the changes that it lacks.
#[derive(Debug, Clone)]
pub(super) struct HnswSteps {
    pub(super) index: VectorIndexRecord,
    pub(super) ids: (u64, u32),
    pub(super) manifest: PersistedHnswManifest,
    pub(super) layer_counts: Option<HnswLayerCounts>,
    pub(super) deltas: Vec<(String, Option<NormalizedVectorRecord>)>,
}

impl HnswSteps {
    pub(super) fn row_count(&self) -> usize {
        self.manifest.row_count
    }
}

/// Whether to change `documents` nodes of a graph of `rows` nodes one by one. A
/// full build uses all processors, so it takes as long as about one change for
/// every twenty rows. Small batches never build the graph again.
pub(super) fn steps_are_cheaper(documents: usize, rows: usize) -> bool {
    documents <= 2 * INCREMENTAL_DOCUMENT_LIMIT || documents < rows / 20
}

pub(super) fn estimated_node_bytes(dimensions: usize, m: usize) -> usize {
    dimensions
        .saturating_mul(4)
        .saturating_add(m.saturating_mul(32))
        .saturating_add(256)
}

impl Midge {
    /// Applies the changes of `deferred` and publishes the graph. `None` when it
    /// has to be built again.
    pub(super) fn apply_deferred_steps(
        &self,
        deferred: &DeferredVectorRebuild,
    ) -> Option<VectorMaintenanceTally> {
        let steps = deferred.steps.as_deref()?;
        match self.apply_hnsw_steps(steps.clone(), deferred.generation) {
            Ok(Some(tally)) => {
                self.clear_vector_maintenance_debt(
                    &deferred.collection,
                    &deferred.field,
                    deferred.generation,
                );
                Some(tally)
            }
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(
                    %error,
                    collection = %deferred.collection,
                    field = %deferred.field,
                    "changing the hnsw graph failed; rebuilding it"
                );
                None
            }
        }
    }

    fn apply_hnsw_steps(
        &self,
        steps: HnswSteps,
        generation: u64,
    ) -> Result<Option<VectorMaintenanceTally>, CassieError> {
        let HnswSteps {
            index,
            ids,
            mut manifest,
            mut layer_counts,
            deltas,
        } = steps;
        let options = index.metadata.hnsw.clone().unwrap_or_default();
        let node_bytes = estimated_node_bytes(index.metadata.dimensions, options.m);
        let (step_nodes, cache_nodes) = (STEP_BYTES / node_bytes, CACHE_BYTES / node_bytes);
        let mut tally = VectorMaintenanceTally::default();
        let mut written_steps = 0_usize;
        let mut pending = deltas.as_slice();
        while !pending.is_empty() {
            // Nodes that a step wrote stay in the cache: this snapshot has not
            // got them. A full cache starts again from a new snapshot.
            let reader = self.begin_data_readonly_tx_for(&index.collection)?;
            let mut maintainer = graph_maintainer(&reader, ids, &index, &manifest, layer_counts);
            while !pending.is_empty() && maintainer.cached_nodes() < cache_nodes.max(1) {
                let (delta, rest) = pending.split_at(1);
                match Self::apply_deltas_to_maintainer(&mut maintainer, delta) {
                    Ok(changed) => tally.documents += changed,
                    Err(MaintainError::Inconsistent(_)) => return Ok(None),
                    Err(MaintainError::Store(error)) => return Err(error),
                }
                pending = rest;
                if maintainer.changed_nodes() >= step_nodes {
                    let changes = maintainer.take_changes();
                    self.write_hnsw_step(&index.collection, ids, &changes, &mut written_steps)?;
                    tally.add_nodes(&changes);
                }
            }
            let changes = maintainer.finish();
            self.write_hnsw_step(&index.collection, ids, &changes, &mut written_steps)?;
            tally.add_nodes(&changes);
            update_manifest(&mut manifest, &changes);
            layer_counts = changes.layer_counts;
        }
        if self.collection_generation(&index.collection)? != generation {
            return Ok(None);
        }
        retry_bulk_write_stall(|| {
            let mut tx = self.begin_data_rw_tx_for(&index.collection)?;
            Self::stage_graph_header(&mut tx, ids, (generation, manifest.clone()), layer_counts)?;
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)
        })?;
        Ok(Some(tally))
    }

    fn write_hnsw_step(
        &self,
        collection: &str,
        ids: (u64, u32),
        changes: &MaintainedGraph,
        written_steps: &mut usize,
    ) -> Result<(), CassieError> {
        self.commit_index_build_batch(collection, |tx| {
            Self::stage_changed_nodes(tx, ids, changes)
        })?;
        *written_steps += 1;
        if written_steps.is_multiple_of(FLUSH_INTERVAL_STEPS) {
            self.flush_index_build(collection)?;
        }
        Ok(())
    }
}

impl VectorMaintenanceTally {
    fn add_nodes(&mut self, changes: &MaintainedGraph) {
        self.nodes_read += changes.nodes_read;
        self.nodes_written += changes.puts.len();
        self.nodes_deleted += changes.deletes.len();
    }
}
