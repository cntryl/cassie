//! Changes the lists of an `IVFFlat` index for the rows that a commit changed.
//!
//! The centroids stay. A changed row leaves its old list and joins the list of
//! the nearest centroid. The index is trained again when it has passed the next
//! power of two in rows, up to the size of the training sample: later rows
//! would not make the sample larger.

use super::super::codec::{
    decode_normalized_vector, decode_vector_index_state, encode_vector_index_state,
    PersistedIvfManifest, PersistedVectorIndexState,
};
use super::super::incremental::Deltas;
use super::super::math::{nearest_ivfflat_centroid, round_ivf_radius, update_ivf_radius};
use super::{CassieError, Midge, NormalizedVectorRecord, VectorIndexRecord, VectorIndexState};
use crate::adapter::{
    check_document_write_failure_point, key_encoding, AdapterTransaction, DocumentWriteFailurePoint,
};
use crate::embeddings::IvfFlatIndexOptions;
use crate::vector::source_fingerprint::{
    fold_record_fingerprint, normalized_vector_record_fingerprint,
};

/// The manifest after some changes, and the entries that go with it.
struct ListChanges {
    manifest: PersistedIvfManifest,
    removed: Vec<Vec<u8>>,
    added: Vec<Vec<u8>>,
}

impl Midge {
    /// Brings an `IVFFlat` index up to date with the changed rows of a commit.
    pub(in crate::adapter::vector_indexes) fn maintain_ivfflat_in_tx(
        &self,
        tx: &mut AdapterTransaction,
        (relation_id, field_id): (u64, u32),
        index: &VectorIndexRecord,
        deltas: &Deltas,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        let ids = (relation_id, field_id);
        if let Some(changes) =
            self.ivfflat_list_changes(tx, ids, index, deltas, target_generation)?
        {
            return stage_list_changes(tx, ids, changes);
        }
        let records = self.vector_population_after(index, deltas)?;
        let training = Self::build_ivfflat_training_from_records(index, &records);
        let summary = (training.source_fingerprint, training.row_count);
        let state = VectorIndexState {
            built_generation: 0,
            hnsw_graph: None,
            ivfflat_training: Some(training),
        };
        Self::write_vector_index_state_to_tx(tx, relation_id, field_id, &state)?;
        Self::write_vector_source_summary_to_tx(tx, relation_id, field_id, 0, summary.0, summary.1)
    }

    /// The changes for `deltas`, or `None` when the index must be trained again.
    fn ivfflat_list_changes(
        &self,
        tx: &AdapterTransaction,
        (relation_id, field_id): (u64, u32),
        index: &VectorIndexRecord,
        deltas: &Deltas,
        target_generation: u64,
    ) -> Result<Option<ListChanges>, CassieError> {
        let Some(raw) = tx
            .get(&Self::vector_index_state_key(relation_id, field_id))
            .map_err(CassieError::from)?
        else {
            return Ok(None);
        };
        let Some(manifest) = decode_vector_index_state(&raw)
            .ok()
            .filter(|state| state.built_generation.checked_add(1) == Some(target_generation))
            .and_then(|state| state.ivfflat_training)
            .filter(|manifest| can_be_maintained(manifest, index.metadata.dimensions))
        else {
            return Ok(None);
        };
        let rows_before = manifest.row_count;
        let mut changes = ListChanges {
            manifest,
            removed: Vec::new(),
            added: Vec::new(),
        };
        let entry_key = |list: usize, id: &str| {
            key_encoding::ivfflat_membership_key(relation_id, field_id, list, id)
        };
        // The writing transaction already has the new vectors.
        let stored = self.begin_data_readonly_tx_for(&index.collection)?;
        for (id, record) in deltas {
            let raw = stored
                .get(&Self::normalized_vector_key(relation_id, field_id, id))
                .map_err(CassieError::from)?;
            let old = match raw
                .map(|raw| decode_normalized_vector(&raw, &index.collection, &index.field, id))
            {
                Some(Ok(old)) => Some(old),
                Some(Err(_)) => return Ok(None),
                None => None,
            };
            if same_vector(old.as_ref(), record.as_ref()) {
                continue;
            }
            let old_key = match &old {
                Some(old) => {
                    let Some(list) = changes.leave(old) else {
                        return Ok(None);
                    };
                    let key = entry_key(list, id);
                    if tx.get(&key).map_err(CassieError::from)?.is_none() {
                        return Ok(None);
                    }
                    Some(key)
                }
                None => None,
            };
            let new_key = record
                .as_ref()
                .map(|record| entry_key(changes.join(record), id));
            if old_key != new_key {
                changes.removed.extend(old_key);
                changes.added.extend(new_key);
            }
        }
        let options = index.metadata.ivfflat.clone().unwrap_or_default();
        let rows = changes.manifest.row_count;
        let is_trained = rows > 0 && !needs_training(&options, rows_before, rows);
        Ok(is_trained.then_some(changes))
    }
}

impl ListChanges {
    fn fold(&mut self, record: &NormalizedVectorRecord) {
        self.manifest.source_fingerprint = fold_record_fingerprint(
            self.manifest.source_fingerprint,
            normalized_vector_record_fingerprint(
                &record.id,
                record.metric,
                record.magnitude,
                &record.values,
            ),
        );
    }

    /// Takes `record` out of its list. `None` when the counts contradict it.
    fn leave(&mut self, record: &NormalizedVectorRecord) -> Option<usize> {
        let list = nearest_ivfflat_centroid(&record.values, &self.manifest.centroids);
        let size = self.manifest.list_sizes.get_mut(list)?;
        *size = size.checked_sub(1)?;
        self.manifest.row_count = self.manifest.row_count.checked_sub(1)?;
        self.fold(record);
        Some(list)
    }

    /// Puts `record` into the list of its nearest centroid. The bound of the
    /// list grows when needed. It does not shrink when a row leaves.
    fn join(&mut self, record: &NormalizedVectorRecord) -> usize {
        let list = nearest_ivfflat_centroid(&record.values, &self.manifest.centroids);
        self.manifest.list_sizes[list] += 1;
        self.manifest.row_count += 1;
        self.fold(record);
        let Some(bound) = self.manifest.list_bounds.get_mut(list) else {
            return list;
        };
        let widened = bound.split_last_mut().and_then(|(radius, center)| {
            let mut reach = f64::from(*radius);
            update_ivf_radius(record, center, &mut reach);
            *radius = round_ivf_radius(reach)?;
            Some(())
        });
        if widened.is_none() {
            // Without bounds, a search by inner product reads the rows.
            self.manifest.list_bounds.clear();
        }
        list
    }
}

fn stage_list_changes(
    tx: &mut AdapterTransaction,
    (relation_id, field_id): (u64, u32),
    changes: ListChanges,
) -> Result<(), CassieError> {
    for key in changes.removed {
        tx.delete(key).map_err(CassieError::from)?;
    }
    for key in changes.added {
        tx.put(key, Vec::new(), None).map_err(CassieError::from)?;
    }
    let mut manifest = changes.manifest;
    manifest.membership_count = manifest.row_count;
    let summary = (manifest.source_fingerprint, manifest.row_count);
    let state = PersistedVectorIndexState {
        built_generation: 0,
        hnsw_graph: None,
        ivfflat_training: Some(manifest),
    };
    tx.put(
        Midge::vector_index_state_key(relation_id, field_id),
        encode_vector_index_state(&state)?,
        None,
    )
    .map_err(CassieError::from)?;
    Midge::write_vector_source_summary_to_tx(tx, relation_id, field_id, 0, summary.0, summary.1)?;
    check_document_write_failure_point(DocumentWriteFailurePoint::VectorState)
}

fn same_vector(old: Option<&NormalizedVectorRecord>, new: Option<&NormalizedVectorRecord>) -> bool {
    match (old, new) {
        (None, None) => true,
        (Some(old), Some(new)) => {
            old.magnitude.to_bits() == new.magnitude.to_bits() && old.values == new.values
        }
        _ => false,
    }
}

fn can_be_maintained(manifest: &PersistedIvfManifest, dimensions: usize) -> bool {
    manifest.version == crate::vector::ivfflat::TRAINING_VERSION
        && manifest.trained
        && manifest.lists > 0
        && manifest.membership_count == manifest.row_count
        && manifest.list_sizes.len() == manifest.lists
        && manifest.centroids.len() == manifest.lists
        && manifest
            .centroids
            .iter()
            .all(|centroid| centroid.len() == dimensions)
        && (manifest.list_bounds.is_empty()
            || manifest.list_bounds.len() == manifest.lists
                && manifest
                    .list_bounds
                    .iter()
                    .all(|bound| bound.len() == dimensions + 1))
}

/// Whether the index passed a power of two in rows for which it is trained
/// again. One list needs no training: every row belongs to it.
fn needs_training(options: &IvfFlatIndexOptions, before: usize, after: usize) -> bool {
    let sample = options.training_sample_size.max(options.lists);
    let step = |rows: usize| rows.min(sample).checked_ilog2();
    options.lists > 1 && after > before && step(after) != step(before)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_train_again_at_powers_of_two_up_to_the_sample_size() {
        // Arrange
        let options = IvfFlatIndexOptions {
            lists: 4,
            training_sample_size: 20,
            ..IvfFlatIndexOptions::default()
        };

        // Act
        let trained = (1..200)
            .filter(|rows| needs_training(&options, *rows, rows + 1))
            .map(|rows| rows + 1)
            .collect::<Vec<_>>();

        // Assert
        assert_eq!(trained, [2, 4, 8, 16]);
    }

    #[test]
    fn should_not_train_again_for_one_list_as_well_as_for_deleted_rows() {
        // Arrange
        let one_list = IvfFlatIndexOptions {
            lists: 1,
            ..IvfFlatIndexOptions::default()
        };

        // Act
        let trained = [
            needs_training(&one_list, 3, 4),
            needs_training(&IvfFlatIndexOptions::default(), 8, 7),
        ];

        // Assert
        assert_eq!(trained, [false, false]);
    }
}
