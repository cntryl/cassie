//! Bounded startup verification of the existing `IVFFlat` artifacts.

use std::mem::size_of;

use crate::adapter::{key_encoding, AccountedDocument, AdapterTransaction, OrderedRowScanRequest};
use crate::adapter::{QueryMemoryReservation, StorageRequestContext};
use crate::vector::source_fingerprint::OrderedVectorFingerprint;

use super::super::codec::{
    decode_normalized_vector, decode_vector_index_state, PersistedIvfManifest,
};
use super::super::math::{
    ivfflat_training_order, nearest_ivfflat_centroid, round_ivf_radius, update_ivf_radius,
    IvfListMeans,
};
use super::{CassieError, Midge, NormalizedVectorRecord, Query, VectorIndexRecord};
use crate::adapter::RowDecode;

struct IvfRestartRead<'a, 'request> {
    tx: &'a AdapterTransaction,
    index: &'a VectorIndexRecord,
    controls: &'a StorageRequestContext<'request>,
    relation_id: u64,
    field_id: u32,
}

impl Midge {
    pub(super) fn ivfflat_restart_matches(
        &self,
        index: &VectorIndexRecord,
        generation: u64,
        controls: &StorageRequestContext<'_>,
    ) -> Result<bool, CassieError> {
        let (relation_id, field_id) = self.vector_storage_ids(&index.collection, &index.field)?;
        let tx = self.begin_data_readonly_tx_for(&index.collection)?;
        let Some(raw) = tx
            .get(&Self::vector_index_state_key(relation_id, field_id))
            .map_err(CassieError::from)?
        else {
            return Ok(false);
        };
        // Every decoded sequence advances over an encoded length or element
        // before retaining its next item. Allow for Vec slots, growth and raw bytes.
        let _state_memory = controls.reserve_query_memory(mult(raw.len(), 16)?)?;
        let Ok(state) = decode_vector_index_state(&raw) else {
            return Ok(false);
        };
        let Some(manifest) = state.ivfflat_training.as_ref() else {
            return Ok(false);
        };
        if state.hnsw_graph.is_some()
            || state.built_generation != generation
            || !manifest_shape_matches(index, manifest)
        {
            return Ok(false);
        }
        let read = IvfRestartRead {
            tx: &tx,
            index,
            controls,
            relation_id,
            field_id,
        };
        Ok(
            read.source_records_match(self, generation, manifest.row_count)?
                && read.training_matches(manifest)?
                && read.membership_count_matches(manifest.membership_count)?
                && read.summary_matches(generation, manifest)?,
        )
    }
}

impl IvfRestartRead<'_, '_> {
    fn source_records_match(
        &self,
        midge: &Midge,
        generation: u64,
        row_count: usize,
    ) -> Result<bool, CassieError> {
        let floor =
            match Midge::normalized_generation_floor(self.tx, self.relation_id, self.field_id) {
                Ok(floor) => floor,
                Err(CassieError::Parse(_)) => return Ok(false),
                Err(error) => return Err(error),
            };
        let mut seen = 0usize;
        let matched = visit_source_vectors(midge, self.index, self.controls, |mut source| {
            let key = Midge::normalized_vector_key(self.relation_id, self.field_id, &source.id);
            let Some(raw) = self.tx.get(&key).map_err(CassieError::from)? else {
                return Ok(false);
            };
            let _memory = self.controls.reserve_query_memory(row_bytes(
                self.index,
                source.id.len(),
                raw.len(),
            )?)?;
            let Ok(observed) = decode_normalized_vector(
                &raw,
                &self.index.collection,
                &self.index.field,
                &source.id,
            ) else {
                return Ok(false);
            };
            if !super::super::normalized_generation_is_current(
                floor,
                observed.built_generation,
                generation,
            ) {
                return Ok(false);
            }
            source.built_generation = observed.built_generation;
            seen += 1;
            Ok(source == observed)
        })?;
        Ok(matched && seen == row_count)
    }

    fn training_matches(&self, manifest: &PersistedIvfManifest) -> Result<bool, CassieError> {
        let cells = mult(manifest.lists, self.index.metadata.dimensions)?;
        let _work_memory = self
            .controls
            .reserve_query_memory(add(&[mult(cells, 24)?, mult(manifest.lists, 256)?])?)?;
        let mut visit = TrainingCheck::new(manifest, self.index.metadata.dimensions);
        let matched = self.visit_normalized_records(|record| visit.push(self, &record))?;
        let (totals_match, means) = visit.finish();
        if !matched || !totals_match {
            return Ok(false);
        }
        let Some(means) = means else {
            return Ok(manifest.list_bounds.is_empty());
        };
        let Some(mut bounds) = means.centers() else {
            return Ok(manifest.list_bounds.is_empty());
        };
        let mut radii = vec![0.0; bounds.len()];
        let matched = self.visit_normalized_records(|record| {
            let list = nearest_ivfflat_centroid(&record.values, &manifest.centroids);
            update_ivf_radius(&record, &bounds[list], &mut radii[list]);
            Ok(true)
        })?;
        if !matched {
            return Ok(false);
        }
        for (bound, radius) in bounds.iter_mut().zip(radii) {
            let Some(radius) = round_ivf_radius(radius) else {
                return Ok(manifest.list_bounds.is_empty());
            };
            bound.push(radius);
        }
        Ok(bounds == manifest.list_bounds)
    }

    fn visit_normalized_records(
        &self,
        mut visit: impl FnMut(NormalizedVectorRecord) -> Result<bool, CassieError>,
    ) -> Result<bool, CassieError> {
        let prefix = Midge::normalized_vector_prefix(self.relation_id, self.field_id);
        let query = Query::new().prefix(prefix.clone().into());
        for entry in self.tx.scan(&query).map_err(CassieError::from)? {
            self.controls.check_interruption()?;
            let (key, raw) = entry.map_err(CassieError::from)?;
            let _memory =
                self.controls
                    .reserve_query_memory(row_bytes(self.index, key.len(), raw.len())?)?;
            let Some(id) = key_encoding::utf8_suffix_after_prefix(&key, &prefix) else {
                return Ok(false);
            };
            if Midge::normalized_vector_key(self.relation_id, self.field_id, &id) != key.as_ref() {
                return Ok(false);
            }
            let Ok(record) =
                decode_normalized_vector(&raw, &self.index.collection, &self.index.field, &id)
            else {
                return Ok(false);
            };
            if !visit(record)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn membership_count_matches(&self, membership_count: usize) -> Result<bool, CassieError> {
        let prefix = key_encoding::ivfflat_membership_prefix(self.relation_id, self.field_id);
        let query = Query::new().prefix(prefix.into());
        let mut seen = 0usize;
        for entry in self.tx.scan(&query).map_err(CassieError::from)? {
            self.controls.check_interruption()?;
            let (key, raw) = entry.map_err(CassieError::from)?;
            let _memory = self
                .controls
                .reserve_query_memory(add(&[key.len(), raw.len()])?)?;
            seen += 1;
            if seen > membership_count || !raw.is_empty() {
                return Ok(false);
            }
        }
        Ok(seen == membership_count)
    }

    fn summary_matches(
        &self,
        generation: u64,
        manifest: &PersistedIvfManifest,
    ) -> Result<bool, CassieError> {
        let key = key_encoding::ivfflat_source_summary_key(self.relation_id, self.field_id);
        let Some(raw) = self.tx.get(&key).map_err(CassieError::from)? else {
            return Ok(false);
        };
        let _memory = self
            .controls
            .reserve_query_memory(add(&[key.len(), raw.len()])?)?;
        let Ok(summary) =
            serde_json::from_slice::<super::super::vector_retrieval::HnswSourceSummary>(&raw)
        else {
            return Ok(false);
        };
        Ok(summary.built_generation == generation
            && summary.source_fingerprint == manifest.source_fingerprint
            && summary.row_count == manifest.row_count)
    }
}

struct TrainingCheck<'a> {
    manifest: &'a PersistedIvfManifest,
    fingerprint: OrderedVectorFingerprint,
    means: Option<IvfListMeans>,
    list_sizes: Vec<usize>,
    centroids_seen: usize,
    rows_seen: usize,
}

impl<'a> TrainingCheck<'a> {
    fn new(manifest: &'a PersistedIvfManifest, dimensions: usize) -> Self {
        Self {
            manifest,
            fingerprint: OrderedVectorFingerprint::new(manifest.row_count),
            means: manifest
                .trained
                .then(|| IvfListMeans::new(manifest.lists, dimensions)),
            list_sizes: vec![0; manifest.lists],
            centroids_seen: 0,
            rows_seen: 0,
        }
    }

    fn push(
        &mut self,
        read: &IvfRestartRead<'_, '_>,
        record: &NormalizedVectorRecord,
    ) -> Result<bool, CassieError> {
        let Some(means) = self.means.as_mut() else {
            return Ok(false);
        };
        let order = centroid_order(self.manifest.training_seed, &record.id);
        let centroids = &self.manifest.centroid_ids;
        match centroids
            .binary_search_by(|id| centroid_order(self.manifest.training_seed, id).cmp(&order))
        {
            Ok(index) => {
                if self.manifest.centroids[index] != record.values {
                    return Ok(false);
                }
                self.centroids_seen += 1;
            }
            // Any source row ranked before a persisted centroid belongs to
            // the selected sample ahead of at least one claimed centroid.
            Err(index) if index < centroids.len() => return Ok(false),
            Err(_) => {}
        }
        let list = nearest_ivfflat_centroid(&record.values, &self.manifest.centroids);
        let key =
            key_encoding::ivfflat_membership_key(read.relation_id, read.field_id, list, &record.id);
        if !read
            .tx
            .get(&key)
            .map_err(CassieError::from)?
            .is_some_and(|value| value.is_empty())
        {
            return Ok(false);
        }
        self.list_sizes[list] += 1;
        self.rows_seen += 1;
        self.fingerprint.push(record);
        Ok(means.push(record, list).is_some())
    }

    fn finish(self) -> (bool, Option<IvfListMeans>) {
        let matched = self.rows_seen == self.manifest.row_count
            && self.list_sizes == self.manifest.list_sizes
            && self.centroids_seen == self.manifest.centroid_ids.len()
            && self.fingerprint.finish() == self.manifest.source_fingerprint;
        (matched, self.means)
    }
}

fn manifest_shape_matches(index: &VectorIndexRecord, manifest: &PersistedIvfManifest) -> bool {
    let options = index.metadata.ivfflat.clone().unwrap_or_default();
    let lists = options.lists.max(1).min(manifest.row_count.max(1));
    let trained = manifest.row_count != 0;
    let centroid_count = if trained { lists } else { 0 };
    manifest.version == crate::vector::ivfflat::TRAINING_VERSION
        && trained == manifest.trained
        && manifest.training_seed == options.training_seed
        && manifest.lists == lists
        && manifest.probes == options.probes.max(1).min(lists)
        && manifest.membership_count == manifest.row_count
        && manifest.list_sizes.len() == lists
        && manifest.centroid_ids.len() == centroid_count
        && manifest.centroids.len() == centroid_count
        && manifest
            .centroids
            .iter()
            .all(|values| values.len() == index.metadata.dimensions)
        && manifest.centroid_ids.windows(2).all(|pair| {
            centroid_order(options.training_seed, &pair[0])
                < centroid_order(options.training_seed, &pair[1])
        })
}

fn centroid_order(seed: u64, id: &str) -> (u64, &str) {
    (ivfflat_training_order(seed, id), id)
}

pub(in crate::adapter) fn visit_source_vectors(
    midge: &Midge,
    index: &VectorIndexRecord,
    controls: &StorageRequestContext<'_>,
    mut visit: impl FnMut(NormalizedVectorRecord) -> Result<bool, CassieError>,
) -> Result<bool, CassieError> {
    let mut read = |row: &AccountedDocument| {
        controls.check_interruption()?;
        let row = row.document();
        let _memory = controls.reserve_query_memory(row_bytes(index, row.id.len(), 0)?)?;
        let normalized = Midge::normalized_vector_record_from_value(
            &index.collection,
            &index.field,
            &row.id,
            index.metadata.dimensions,
            index.metadata.metric,
            row.payload.get(&index.field),
        )?;
        normalized.map_or(Ok(true), &mut visit)
    };
    let decode = RowDecode::Projected(vec![index.field.clone()]);
    if midge.collection_uses_column_store(&index.collection)? {
        let mut cursor = midge
            .open_row_cursor(&index.collection, decode)?
            .ok_or_else(|| {
                CassieError::Execution("IVFFlat restart lost its column row cursor".to_owned())
            })?;
        while let Some(row) = cursor.next_accounted_document(midge, controls)? {
            if !read(&row)? {
                return Ok(false);
            }
        }
    } else {
        let mut cursor = midge.open_controlled_ordered_row_cursor(
            OrderedRowScanRequest {
                collection: &index.collection,
                decode,
                start_bound: None,
                end_bound: None,
                reverse: false,
                limit: None,
            },
            controls,
        )?;
        while let Some(row) = cursor.next_accounted_document(midge, controls)? {
            if !read(&row)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(in crate::adapter::vector_indexes) fn reserve_existing_artifacts(
    midge: &Midge,
    index: &VectorIndexRecord,
    controls: &StorageRequestContext<'_>,
    memory: &mut QueryMemoryReservation,
) -> Result<(), CassieError> {
    let (relation_id, field_id) = midge.vector_storage_ids(&index.collection, &index.field)?;
    let tx = midge.begin_data_readonly_tx_for(&index.collection)?;
    for prefix in [
        Midge::normalized_vector_prefix(relation_id, field_id),
        key_encoding::ivfflat_membership_prefix(relation_id, field_id),
        key_encoding::hnsw_graph_node_prefix(relation_id, field_id),
    ] {
        let query = Query::new().prefix(prefix.into());
        for entry in tx.scan(&query).map_err(CassieError::from)? {
            controls.check_interruption()?;
            let (key, value) = entry.map_err(CassieError::from)?;
            // Existing artifacts can overlap their BTree directory, projected
            // diff entries, and the operations of the active publication chunk.
            memory.try_grow(add(&[mult(key.len(), 3)?, mult(value.len(), 2)?, 512])?)?;
        }
    }
    Ok(())
}

pub(in crate::adapter::vector_indexes) fn row_bytes(
    index: &VectorIndexRecord,
    id: usize,
    raw: usize,
) -> Result<usize, CassieError> {
    add(&[
        mult(index.metadata.dimensions, 4 * size_of::<f32>())?,
        mult(id, 4)?,
        index.collection.len(),
        index.field.len(),
        raw,
        512,
    ])
}

pub(in crate::adapter::vector_indexes) fn add(parts: &[usize]) -> Result<usize, CassieError> {
    parts.iter().try_fold(0usize, |total, part| {
        total.checked_add(*part).ok_or_else(overflow)
    })
}

pub(in crate::adapter::vector_indexes) fn mult(
    left: usize,
    right: usize,
) -> Result<usize, CassieError> {
    left.checked_mul(right).ok_or_else(overflow)
}

fn overflow() -> CassieError {
    CassieError::ResourceLimit("vector restart verification size overflow".to_owned())
}
