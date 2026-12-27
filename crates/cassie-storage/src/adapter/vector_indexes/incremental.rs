//! Localized vector index maintenance inside a document write transaction.
//!
//! A commit that changes documents no longer rebuilds each HNSW graph. For the
//! changed documents only, it inserts new nodes, replaces nodes whose vector
//! changed and deletes removed nodes, reading just the graph nodes those
//! operations visit and writing just the nodes whose records changed plus the
//! constant-size manifest and source summary. Normalized-vector sidecars are
//! rewritten for the changed documents alone.
//!
//! A persisted graph that contradicts itself (a missing node, an unsupported
//! version, a stale generation) never fails the user's write. It is repaired by
//! a full rebuild inside the commit when the index is small, and otherwise
//! unpublished with durable maintenance debt and rebuilt right after the commit
//! (or at the next startup), so readers take the labelled exact fallback
//! meanwhile.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[path = "incremental/steps.rs"]
mod steps;

use steps::{steps_are_cheaper, HnswSteps};

use super::codec::{
    decode_hnsw_node, decode_vector_index_state, encode_hnsw_node, encode_vector_index_state,
    PersistedHnswManifest, PersistedVectorIndexState,
};
use super::vector_retrieval::HnswSourceSummary;
use super::{
    check_document_write_failure_point, vector_field_id, CassieError, DocumentWriteFailurePoint,
    Midge, NormalizedVectorRecord, VectorIndexRecord, VectorIndexState,
};
use crate::adapter::{key_encoding, AdapterTransaction, QueryMemoryReservation};
use crate::embeddings::{HnswGraphState, VectorIndexType};
use crate::vector::hnsw::{
    count_node_heights, GraphMaintainer, HnswLayerCounts, MaintainError, MaintainerSeed,
    HNSW_GRAPH_VERSION,
};

/// Largest number of documents one commit maintains inside its transaction. A
/// larger batch is applied after the commit in steps, or by a full rebuild when
/// that is cheaper.
const INCREMENTAL_DOCUMENT_LIMIT: usize = 128;

/// Largest estimated rebuilt graph a commit writes inside its own
/// transaction. A larger one is rebuilt after the commit.
const IN_COMMIT_REBUILD_MAX_BYTES: usize = 256 * 1024;

pub(super) type Deltas = [(String, Option<NormalizedVectorRecord>)];

/// Maintenance-only extension of the JSON summary. Ordinary index reads still
/// decode the unchanged three source fields, as do older releases.
#[derive(Debug, Deserialize, Serialize)]
pub(super) struct HnswMaintenanceSummary {
    #[serde(flatten)]
    pub(super) source: HnswSourceSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hnsw_layer_counts: Option<HnswLayerCounts>,
}

impl HnswMaintenanceSummary {
    pub(super) fn for_graph(built_generation: u64, graph: &HnswGraphState) -> Self {
        Self {
            source: HnswSourceSummary {
                built_generation,
                source_fingerprint: graph.source_fingerprint,
                row_count: graph.row_count,
            },
            hnsw_layer_counts: count_node_heights(&graph.nodes),
        }
    }

    fn load_layer_counts(
        tx: &AdapterTransaction,
        (relation_id, field_id): (u64, u32),
        built_generation: u64,
        manifest: &PersistedHnswManifest,
    ) -> Result<Option<HnswLayerCounts>, CassieError> {
        let raw = tx
            .get(&key_encoding::hnsw_source_summary_key(
                relation_id,
                field_id,
            ))
            .map_err(CassieError::from)?;
        Ok(raw
            .and_then(|raw| serde_json::from_slice::<Self>(&raw).ok())
            .filter(|summary| {
                summary.source.built_generation == built_generation
                    && summary.source.source_fingerprint == manifest.source_fingerprint
                    && summary.source.row_count == manifest.row_count
            })
            .and_then(|summary| summary.hnsw_layer_counts))
    }

    fn stage(
        &self,
        tx: &mut AdapterTransaction,
        (relation_id, field_id): (u64, u32),
    ) -> Result<(), CassieError> {
        let bytes =
            serde_json::to_vec(self).map_err(|error| CassieError::Parse(error.to_string()))?;
        tx.put(
            key_encoding::hnsw_source_summary_key(relation_id, field_id),
            bytes,
            None,
        )
        .map_err(CassieError::from)
    }
}

/// Final normalized-vector state of every document one batch wrote, for one
/// indexed field. `None` means the document no longer has an eligible vector.
#[derive(Debug, Clone)]
pub(in crate::adapter) struct VectorFieldWrites {
    pub(in crate::adapter) field: String,
    pub(in crate::adapter) deltas: Vec<(String, Option<NormalizedVectorRecord>)>,
}

/// Cost of the maintenance one commit performed for one index.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct VectorMaintenanceTally {
    pub(crate) documents: usize,
    pub(crate) nodes_read: usize,
    pub(crate) nodes_written: usize,
    pub(crate) nodes_deleted: usize,
    pub(crate) full_rebuild: bool,
}

#[derive(Debug, Clone)]
pub(in crate::adapter) struct DeferredVectorRebuild {
    collection: String,
    field: String,
    generation: u64,
    /// The changes that the index lacks. Without them it is built again.
    steps: Option<Box<HnswSteps>>,
}

/// Maintenance a batch staged, applied to the metrics only once it commits.
#[derive(Debug, Default)]
pub(in crate::adapter) struct VectorMaintenanceOutcome {
    tallies: Vec<VectorMaintenanceTally>,
    deferred: Vec<DeferredVectorRebuild>,
}

/// Vector work of one document write batch.
#[derive(Debug, Default)]
pub(in crate::adapter) struct VectorBatchWork {
    pub(in crate::adapter) writes_by_collection: BTreeMap<String, Vec<VectorFieldWrites>>,
    pub(in crate::adapter) maintenance: VectorMaintenanceOutcome,
    pub(in crate::adapter) write_memory: Vec<QueryMemoryReservation>,
}

/// Loads the nodes that the maintenance of a stored graph visits.
type NodeLoader<'a> = Box<
    dyn FnMut(&str) -> Result<Option<crate::embeddings::HnswGraphNode>, MaintainError<CassieError>>
        + 'a,
>;

/// Starts the maintenance of the graph that `reader` has.
fn graph_maintainer<'a>(
    reader: &'a AdapterTransaction,
    (relation_id, field_id): (u64, u32),
    index: &VectorIndexRecord,
    manifest: &PersistedHnswManifest,
    layer_counts: Option<HnswLayerCounts>,
) -> GraphMaintainer<NodeLoader<'a>, CassieError> {
    let load: NodeLoader<'a> = Box::new(move |id: &str| {
        let key = key_encoding::hnsw_graph_node_key(relation_id, field_id, id);
        let Some(raw) = reader
            .get(&key)
            .map_err(CassieError::from)
            .map_err(MaintainError::Store)?
        else {
            return Ok(None);
        };
        decode_hnsw_node(&raw, id)
            .map(Some)
            .map_err(|_| MaintainError::<CassieError>::Inconsistent("invalid-node"))
    });
    GraphMaintainer::new(
        MaintainerSeed {
            entry_point: manifest.entry_point.clone(),
            max_layer: manifest.max_layer,
            row_count: manifest.row_count,
            source_fingerprint: manifest.source_fingerprint,
            metric: manifest.metric,
            options: index.metadata.hnsw.clone().unwrap_or_default(),
        },
        load,
    )
    .with_layer_counts(layer_counts)
}

fn update_manifest(
    manifest: &mut PersistedHnswManifest,
    maintained: &crate::vector::hnsw::MaintainedGraph,
) {
    manifest.version = HNSW_GRAPH_VERSION;
    manifest.source_fingerprint = maintained.source_fingerprint;
    manifest.row_count = maintained.row_count;
    manifest.entry_point.clone_from(&maintained.entry_point);
    manifest.max_layer = maintained.max_layer;
}

enum Incremental {
    Applied(VectorMaintenanceTally),
    Rebuild {
        rows_hint: Option<usize>,
    },
    /// Too much for one transaction, but cheaper than a full rebuild.
    Steps(Box<HnswSteps>),
}

impl Midge {
    /// Final normalized-vector state of each written document, per indexed field.
    pub(in crate::adapter) fn vector_field_writes<'a>(
        indexes: &[VectorIndexRecord],
        writes: &(impl Iterator<Item = (&'a str, &'a [NormalizedVectorRecord])> + Clone),
        display_collection: Option<&str>,
    ) -> Vec<VectorFieldWrites> {
        indexes
            .iter()
            .map(|index| {
                let mut finals = BTreeMap::new();
                for (id, records) in writes.clone() {
                    let record = records
                        .iter()
                        .find(|record| record.field == index.field)
                        .map(|record| {
                            let mut record = record.clone();
                            if let Some(display) = display_collection {
                                record.collection = display.to_string();
                            }
                            record
                        });
                    finals.insert(id.to_owned(), record);
                }
                VectorFieldWrites {
                    field: index.field.clone(),
                    deltas: finals.into_iter().collect(),
                }
            })
            .collect()
    }

    /// The complete eligible population of `index` after `deltas` apply.
    pub(super) fn vector_population_after(
        &self,
        index: &VectorIndexRecord,
        deltas: &Deltas,
    ) -> Result<Vec<NormalizedVectorRecord>, CassieError> {
        let mut records = self.normalized_vector_records_for_index(index)?;
        records.retain(|record| !deltas.iter().any(|(id, _)| id == &record.id));
        records.extend(deltas.iter().filter_map(|(_, record)| record.clone()));
        records.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(records)
    }

    /// Brings every vector index of a changed collection up to date with the
    /// batch's document writes, inside the writing transaction.
    pub(in crate::adapter) fn refresh_vector_index_states_in_tx(
        &self,
        tx: &mut crate::adapter::AdapterTransaction,
        row_schema: &super::super::RowSchema,
        indexes: &[VectorIndexRecord],
        writes: &[VectorFieldWrites],
        (target_generation, outcome): (u64, &mut VectorMaintenanceOutcome),
    ) -> Result<(), CassieError> {
        for index in indexes {
            let field_id = vector_field_id(row_schema, &index.field)?;
            let deltas = writes
                .iter()
                .find(|candidate| candidate.field == index.field)
                .map_or(&[][..], |candidate| candidate.deltas.as_slice());
            match index.metadata.index_type {
                VectorIndexType::Hnsw => self.maintain_hnsw_in_tx(
                    tx,
                    (row_schema.relation_id, field_id),
                    index,
                    deltas,
                    (target_generation, outcome),
                )?,
                VectorIndexType::IvfFlat => self.maintain_ivfflat_in_tx(
                    tx,
                    (row_schema.relation_id, field_id),
                    index,
                    deltas,
                    target_generation,
                )?,
                VectorIndexType::BruteForce => {}
            }
        }
        Ok(())
    }

    fn maintain_hnsw_in_tx(
        &self,
        tx: &mut crate::adapter::AdapterTransaction,
        ids: (u64, u32),
        index: &VectorIndexRecord,
        deltas: &Deltas,
        (target_generation, outcome): (u64, &mut VectorMaintenanceOutcome),
    ) -> Result<(), CassieError> {
        let (rows_hint, steps) =
            match Self::apply_hnsw_deltas(tx, ids, index, deltas, target_generation)? {
                Incremental::Applied(tally) => {
                    outcome.tallies.push(tally);
                    return Ok(());
                }
                Incremental::Rebuild { rows_hint } => (rows_hint, None),
                Incremental::Steps(steps) => (Some(steps.row_count()), Some(steps)),
            };
        let options = index.metadata.hnsw.clone().unwrap_or_default();
        let node_bytes = steps::estimated_node_bytes(index.metadata.dimensions, options.m);
        let too_large = |rows: usize| rows.saturating_mul(node_bytes) > IN_COMMIT_REBUILD_MAX_BYTES;
        let records = if rows_hint.is_some_and(|rows| too_large(rows.saturating_add(deltas.len())))
        {
            None
        } else {
            Some(self.vector_population_after(index, deltas)?)
                .filter(|records| !too_large(records.len()))
        };
        let Some(records) = records else {
            Self::unpublish_hnsw_in_tx(
                tx,
                ids,
                (&index.collection, &index.field),
                target_generation,
            )?;
            outcome.deferred.push(DeferredVectorRebuild {
                collection: index.collection.clone(),
                field: index.field.clone(),
                generation: target_generation,
                steps,
            });
            return Ok(());
        };
        let graph = Self::build_hnsw_graph_from_records(index, records);
        let tally = VectorMaintenanceTally {
            documents: deltas.len(),
            nodes_written: graph.nodes.len(),
            full_rebuild: true,
            ..VectorMaintenanceTally::default()
        };
        let state = VectorIndexState {
            built_generation: 0,
            hnsw_graph: Some(graph),
            ivfflat_training: None,
        };
        Self::write_vector_index_state_to_tx(tx, ids.0, ids.1, &state)?;
        if let Some(graph) = state.hnsw_graph.as_ref() {
            HnswMaintenanceSummary::for_graph(0, graph).stage(tx, ids)?;
        }
        outcome.tallies.push(tally);
        Ok(())
    }

    /// Deletes the manifest and source summary so readers take the exact
    /// fallback, and records the durable debt that a rebuild repays.
    fn unpublish_hnsw_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        (relation_id, field_id): (u64, u32),
        (collection, field): (&str, &str),
        target_generation: u64,
    ) -> Result<(), CassieError> {
        tx.delete(Self::vector_index_state_key(relation_id, field_id))
            .map_err(CassieError::from)?;
        tx.delete(super::super::key_encoding::hnsw_source_summary_key(
            relation_id,
            field_id,
        ))
        .map_err(CassieError::from)?;
        Self::record_vector_maintenance_debt_in_tx(tx, collection, field, target_generation)
    }

    /// Applies `deltas` to the persisted graph node by node, or reports that
    /// the graph must be rebuilt instead.
    fn apply_hnsw_deltas(
        tx: &mut crate::adapter::AdapterTransaction,
        (relation_id, field_id): (u64, u32),
        index: &VectorIndexRecord,
        deltas: &Deltas,
        target_generation: u64,
    ) -> Result<Incremental, CassieError> {
        let Some(raw) = tx
            .get(&Self::vector_index_state_key(relation_id, field_id))
            .map_err(CassieError::from)?
        else {
            return Ok(Incremental::Rebuild { rows_hint: None });
        };
        let Some((generation, manifest)) = decode_vector_index_state(&raw)
            .ok()
            .filter(|persisted| {
                persisted.built_generation.checked_add(1) == Some(target_generation)
            })
            .and_then(|persisted| {
                persisted
                    .hnsw_graph
                    .map(|manifest| (persisted.built_generation, manifest))
            })
        else {
            return Ok(Incremental::Rebuild { rows_hint: None });
        };
        let rows_hint = Some(manifest.row_count);
        let current = manifest.version == HNSW_GRAPH_VERSION
            && manifest.metric == index.metadata.metric
            && manifest.dimensions == index.metadata.dimensions;
        let is_large = deltas.len() > INCREMENTAL_DOCUMENT_LIMIT;
        if !current || is_large && !steps_are_cheaper(deltas.len(), manifest.row_count) {
            return Ok(Incremental::Rebuild { rows_hint });
        }
        let ids = (relation_id, field_id);
        let layer_counts =
            HnswMaintenanceSummary::load_layer_counts(tx, ids, generation, &manifest)?;
        if is_large {
            return Ok(Incremental::Steps(Box::new(HnswSteps {
                index: index.clone(),
                ids,
                manifest,
                layer_counts,
                deltas: deltas.to_vec(),
            })));
        }
        let (maintained, documents) = {
            let mut maintainer = graph_maintainer(tx, ids, index, &manifest, layer_counts);
            match Self::apply_deltas_to_maintainer(&mut maintainer, deltas) {
                Ok(documents) => (maintainer.finish(), documents),
                Err(MaintainError::Inconsistent(reason)) => {
                    tracing::warn!(
                        reason,
                        collection = %index.collection,
                        field = %index.field,
                        "hnsw graph is inconsistent; rebuilding instead of maintaining it"
                    );
                    return Ok(Incremental::Rebuild { rows_hint });
                }
                Err(MaintainError::Store(error)) => return Err(error),
            }
        };
        let tally = VectorMaintenanceTally {
            documents,
            nodes_read: maintained.nodes_read,
            nodes_written: maintained.puts.len(),
            nodes_deleted: maintained.deletes.len(),
            full_rebuild: false,
        };
        Self::write_maintained_graph(tx, ids, &manifest, &maintained)?;
        Ok(Incremental::Applied(tally))
    }

    /// Stages the changed nodes and the new manifest and summary.
    fn write_maintained_graph(
        tx: &mut crate::adapter::AdapterTransaction,
        ids: (u64, u32),
        manifest: &PersistedHnswManifest,
        maintained: &crate::vector::hnsw::MaintainedGraph,
    ) -> Result<(), CassieError> {
        Self::stage_changed_nodes(tx, ids, maintained)?;
        let mut manifest = manifest.clone();
        update_manifest(&mut manifest, maintained);
        Self::stage_graph_header(tx, ids, (0, manifest), maintained.layer_counts)?;
        check_document_write_failure_point(DocumentWriteFailurePoint::VectorState)
    }

    fn stage_changed_nodes(
        tx: &mut AdapterTransaction,
        (relation_id, field_id): (u64, u32),
        maintained: &crate::vector::hnsw::MaintainedGraph,
    ) -> Result<(), CassieError> {
        for node in &maintained.puts {
            tx.put(
                key_encoding::hnsw_graph_node_key(relation_id, field_id, &node.id),
                encode_hnsw_node(node)?,
                None,
            )
            .map_err(CassieError::from)?;
        }
        for id in &maintained.deletes {
            tx.delete(key_encoding::hnsw_graph_node_key(relation_id, field_id, id))
                .map_err(CassieError::from)?;
        }
        Ok(())
    }

    /// Stages the manifest that makes the graph usable, and its summary.
    fn stage_graph_header(
        tx: &mut AdapterTransaction,
        (relation_id, field_id): (u64, u32),
        (built_generation, manifest): (u64, PersistedHnswManifest),
        hnsw_layer_counts: Option<HnswLayerCounts>,
    ) -> Result<(), CassieError> {
        let summary = HnswMaintenanceSummary {
            source: HnswSourceSummary {
                built_generation,
                source_fingerprint: manifest.source_fingerprint,
                row_count: manifest.row_count,
            },
            hnsw_layer_counts,
        };
        let state = PersistedVectorIndexState {
            built_generation,
            hnsw_graph: Some(manifest),
            ivfflat_training: None,
        };
        tx.put(
            Self::vector_index_state_key(relation_id, field_id),
            encode_vector_index_state(&state)?,
            None,
        )
        .map_err(CassieError::from)?;
        summary.stage(tx, (relation_id, field_id))
    }

    fn apply_deltas_to_maintainer<L>(
        maintainer: &mut GraphMaintainer<L, CassieError>,
        deltas: &Deltas,
    ) -> Result<usize, MaintainError<CassieError>>
    where
        L: FnMut(
            &str,
        )
            -> Result<Option<crate::embeddings::HnswGraphNode>, MaintainError<CassieError>>,
    {
        let mut changed = 0usize;
        for (id, record) in deltas {
            let stored = maintainer.stored_vector(id)?;
            match (stored, record) {
                (None, None) => {}
                (Some(_), None) => {
                    maintainer.remove(id)?;
                    changed += 1;
                }
                (None, Some(record)) => {
                    maintainer.insert(record)?;
                    changed += 1;
                }
                (Some((vector, magnitude)), Some(record)) => {
                    if vector != record.values || magnitude.to_bits() != record.magnitude.to_bits()
                    {
                        maintainer.remove(id)?;
                        maintainer.insert(record)?;
                        changed += 1;
                    }
                }
            }
        }
        Ok(changed)
    }

    /// Rebuilds one HNSW index from the committed documents and republishes it
    /// in bounded transactions. Repays maintenance debt after a commit left the
    /// index unpublished.
    pub(in crate::adapter) fn rebuild_hnsw_index_for_repair(
        &self,
        collection: &str,
        field: &str,
    ) -> Result<(), CassieError> {
        let Some(index) = self.get_vector_index_definition(collection, field)? else {
            return Ok(());
        };
        if index.metadata.index_type != VectorIndexType::Hnsw {
            return Ok(());
        }
        let records = self.normalized_vector_records_for_index(&index)?;
        let state = VectorIndexState {
            built_generation: 0,
            hnsw_graph: Some(Self::build_hnsw_graph_from_records(&index, records.clone())),
            ivfflat_training: None,
        };
        self.write_initial_vector_index_sidecars(&index, &records, &state)
    }

    /// Records a durable commit's maintenance costs, then repairs the indexes
    /// the commit unpublished because they were too large to rebuild inside it.
    pub(in crate::adapter) fn publish_vector_maintenance(
        &self,
        outcome: &VectorMaintenanceOutcome,
    ) {
        for tally in &outcome.tallies {
            self.vector_index_maintenance_metrics.record_commit(tally);
        }
        for deferred in &outcome.deferred {
            if let Some(tally) = self.apply_deferred_steps(deferred) {
                self.vector_index_maintenance_metrics.record_commit(&tally);
                continue;
            }
            self.vector_index_maintenance_metrics.record_deferred();
            self.repair_vector_maintenance_debt(
                &deferred.collection,
                &deferred.field,
                deferred.generation,
            );
        }
    }

    /// Stamps the batch's changed normalized vectors with the new generation.
    /// Unchanged records keep the generation they were last written at.
    pub(in crate::adapter) fn stamp_normalized_vectors_generation_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        row_schema: &super::super::RowSchema,
        built_generation: u64,
        writes: &[VectorFieldWrites],
    ) -> Result<(), CassieError> {
        for write in writes {
            let field_id = vector_field_id(row_schema, &write.field)?;
            for record in write
                .deltas
                .iter()
                .filter_map(|(_, record)| record.as_ref())
            {
                let mut record = record.clone();
                record.built_generation = built_generation;
                tx.put(
                    Self::normalized_vector_key(row_schema.relation_id, field_id, &record.id),
                    super::codec::encode_normalized_vector(&record)?,
                    None,
                )
                .map_err(CassieError::from)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{HnswMaintenanceSummary, HnswSourceSummary};
    use crate::vector::hnsw::HnswLayerCounts;

    #[test]
    fn should_keep_hnsw_height_counts_compatible_with_legacy_source_summaries() {
        // Arrange
        let before = br#"{"built_generation":3,"source_fingerprint":17,"row_count":5}"#;
        let mut counts = HnswLayerCounts::default();
        counts[0] = 4;
        counts[1] = 1;

        // Act
        let mut extended: HnswMaintenanceSummary =
            serde_json::from_slice(before).expect("decode legacy summary for maintenance");
        assert_eq!(extended.hnsw_layer_counts, None);
        assert_eq!(
            serde_json::to_vec(&extended)
                .expect("encode absent counts")
                .as_slice(),
            before.as_slice()
        );
        extended.hnsw_layer_counts = Some(counts);
        let bytes = serde_json::to_vec(&extended).expect("encode extended summary");
        let decoded: HnswMaintenanceSummary =
            serde_json::from_slice(&bytes).expect("decode extended summary");
        let read_only: HnswSourceSummary =
            serde_json::from_slice(&bytes).expect("legacy reader ignores counts");

        // Assert
        assert_eq!(decoded.hnsw_layer_counts, Some(counts));
        assert_eq!(read_only.built_generation, 3);
        assert_eq!(read_only.source_fingerprint, 17);
        assert_eq!(read_only.row_count, 5);
    }
}
