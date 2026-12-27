use super::bounded_write::SummaryPolicy;
use super::codec::PersistedIvfManifest;
use super::math::{ivfflat_training_order, list_bounds, nearest_ivfflat_centroid};
use super::{
    collect_scan, CassieError, Midge, NormalizedVectorRecord, Query, VectorIndexRecord,
    VectorIndexState,
};
use crate::adapter::{StorageRequestContext, UnrepairedIndex};
use std::collections::BTreeMap;

#[path = "ivfflat/maintain.rs"]
mod maintain;
#[path = "ivfflat/restart.rs"]
pub(super) mod restart;
pub(super) use restart::visit_source_vectors;

impl Midge {
    /// Audits every persisted `IVFFlat` sidecar and rebuilds latest-only state from source rows.
    ///
    /// # Errors
    ///
    /// Returns an error when index definitions or source rows cannot be read or repaired.
    pub fn reconcile_ivfflat_indexes(
        &self,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        self.reconcile_each_ivfflat_index(controls, |_, error| Err(error))
    }

    /// Like [`Self::reconcile_ivfflat_indexes`], but an index whose repair a
    /// memory limit refuses is left unused and named instead of failing.
    ///
    /// # Errors
    ///
    /// Returns every other error of the reconciliation.
    pub fn reconcile_ivfflat_indexes_at_startup(
        &self,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Vec<UnrepairedIndex>, CassieError> {
        let mut unrepaired = Vec::new();
        self.reconcile_each_ivfflat_index(controls, |index, error| {
            let artifact = format!("ivfflat_repair:{}", index.field);
            let refused = UnrepairedIndex::from_refusal(&index.collection, artifact, error)?;
            self.discard_vector_index_state(&index.collection, &index.field)?;
            unrepaired.push(refused);
            Ok(())
        })?;
        Ok(unrepaired)
    }

    fn reconcile_each_ivfflat_index(
        &self,
        controls: &StorageRequestContext<'_>,
        mut on_error: impl FnMut(&VectorIndexRecord, CassieError) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        for index in self
            .list_vector_index_definitions_canonical()?
            .into_iter()
            .filter(|index| {
                index.metadata.index_type == crate::embeddings::VectorIndexType::IvfFlat
            })
        {
            controls.check_interruption()?;
            let write_gate = self.collection_write_gate(&index.collection);
            let _write_guard = write_gate.lock();
            if let Err(error) = self.reconcile_ivfflat_index(&index, controls) {
                on_error(&index, error)?;
            }
        }
        Ok(())
    }

    fn reconcile_ivfflat_index(
        &self,
        index: &VectorIndexRecord,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        let generation = self.collection_generation(&index.collection)?;
        if self.ivfflat_restart_matches(index, generation, controls)? {
            return Ok(());
        }

        // The existing repair publishes sidecar deltas in bounded transactions.
        // Admit its caller-owned source, training and diff capacity before
        // invoking publish-last repair, so refusal preserves the prior artifacts.
        let mut memory = controls.reserve_query_memory(1024)?;
        restart::reserve_existing_artifacts(self, index, controls, &mut memory)?;
        let mut records = Vec::new();
        restart::visit_source_vectors(self, index, controls, |record| {
            let estimate = restart::row_bytes(index, record.id.len(), 0)?;
            memory.try_grow(restart::add(&[restart::mult(estimate, 6)?, 1024])?)?;
            records.try_reserve_exact(1).map_err(|error| {
                CassieError::ResourceLimit(format!(
                    "unable to retain IVFFlat repair source: {error}"
                ))
            })?;
            records.push(record);
            Ok(true)
        })?;
        records.sort_unstable_by(|left, right| left.id.cmp(&right.id));
        controls.check_interruption()?;
        let training = Self::build_ivfflat_training_from_records(index, &records);
        controls.check_interruption()?;
        self.rebuild_ivfflat_sidecars(index, generation, &records, training)
    }

    fn rebuild_ivfflat_sidecars(
        &self,
        index: &VectorIndexRecord,
        generation: u64,
        records: &[NormalizedVectorRecord],
        training: crate::embeddings::IvfFlatTrainingState,
    ) -> Result<(), CassieError> {
        let state = VectorIndexState {
            built_generation: generation,
            hnsw_graph: None,
            ivfflat_training: Some(training),
        };
        self.publish_vector_sidecars(
            &index.collection,
            &index.field,
            Some(records),
            Some(state),
            SummaryPolicy::Refresh,
        )
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn rebuild_ivfflat_training(
        &self,
        index: &VectorIndexRecord,
    ) -> Result<crate::embeddings::IvfFlatTrainingState, CassieError> {
        let records = self.list_normalized_vectors(&index.collection, &index.field)?;
        Ok(Self::build_ivfflat_training_from_records(index, &records))
    }

    pub(super) fn build_ivfflat_training_from_records(
        index: &VectorIndexRecord,
        records: &[NormalizedVectorRecord],
    ) -> crate::embeddings::IvfFlatTrainingState {
        let options = index.metadata.ivfflat.clone().unwrap_or_default();
        let row_count = records.len();
        let lists = options.lists.max(1).min(row_count.max(1));
        let probes = options.probes.max(1).min(lists);
        let source_fingerprint = crate::vector::normalized_vector_source_fingerprint(records);

        if records.is_empty() {
            return crate::embeddings::IvfFlatTrainingState {
                version: crate::vector::ivfflat::TRAINING_VERSION,
                source_fingerprint,
                trained: false,
                row_count,
                lists,
                probes,
                training_seed: options.training_seed,
                centroid_ids: Vec::new(),
                centroids: Vec::new(),
                assignments: std::collections::BTreeMap::default(),
                list_sizes: vec![0; lists],
                list_bounds: Vec::new(),
            };
        }

        let mut sample = records.iter().collect::<Vec<_>>();
        sample.sort_by_key(|record| ivfflat_training_order(options.training_seed, &record.id));
        sample.truncate(options.training_sample_size.min(sample.len()).max(lists));

        let mut centroids = sample
            .iter()
            .take(lists)
            .map(|record| record.values.clone())
            .collect::<Vec<_>>();
        while centroids.len() < lists {
            centroids.push(records[centroids.len() % records.len()].values.clone());
        }
        let centroid_ids = sample
            .iter()
            .take(lists)
            .map(|record| record.id.clone())
            .collect::<Vec<_>>();

        let mut assignments = std::collections::BTreeMap::new();
        let mut list_sizes = vec![0usize; lists];
        for record in records {
            let list = nearest_ivfflat_centroid(&record.values, &centroids);
            assignments.insert(record.id.clone(), list);
            if let Some(size) = list_sizes.get_mut(list) {
                *size += 1;
            }
        }

        let list_bounds = list_bounds(records, &assignments, &centroids);

        crate::embeddings::IvfFlatTrainingState {
            version: crate::vector::ivfflat::TRAINING_VERSION,
            source_fingerprint,
            trained: true,
            row_count,
            lists,
            probes,
            training_seed: options.training_seed,
            centroid_ids,
            centroids,
            assignments,
            list_sizes,
            list_bounds,
        }
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn refresh_ivfflat_indexes_for_collection(
        &self,
        collection: &str,
    ) -> Result<usize, CassieError> {
        let mut refreshed = 0usize;
        for index in self.list_vector_indexes_canonical()? {
            if index.collection != collection
                || index.metadata.index_type != crate::embeddings::VectorIndexType::IvfFlat
            {
                continue;
            }
            let state = VectorIndexState {
                built_generation: 0,
                hnsw_graph: None,
                ivfflat_training: Some(self.rebuild_ivfflat_training(&index)?),
            };
            self.write_vector_index_state(
                &index.collection,
                &index.field,
                state,
                SummaryPolicy::Refresh,
            )?;
            refreshed += 1;
        }
        Ok(refreshed)
    }
}

pub(super) fn load_ivfflat_manifest(
    tx: &crate::adapter::AdapterTransaction,
    relation_id: u64,
    field_id: u32,
    manifest: PersistedIvfManifest,
) -> Result<crate::embeddings::IvfFlatTrainingState, CassieError> {
    let prefix = super::super::key_encoding::ivfflat_membership_prefix(relation_id, field_id);
    let scan = tx.scan(&Query::new().prefix(prefix.clone().into()));
    let assignments = load_ivfflat_assignments(scan, &prefix)?;
    Ok(crate::embeddings::IvfFlatTrainingState {
        version: manifest.version,
        source_fingerprint: manifest.source_fingerprint,
        trained: manifest.trained,
        row_count: manifest.row_count,
        lists: manifest.lists,
        probes: manifest.probes,
        training_seed: manifest.training_seed,
        centroid_ids: manifest.centroid_ids,
        centroids: manifest.centroids,
        assignments,
        list_sizes: manifest.list_sizes,
        list_bounds: manifest.list_bounds,
    })
}

fn load_ivfflat_assignments(
    scan: cntryl_midge::MidgeResult<cntryl_midge::ScanIterator<'_>>,
    prefix: &[u8],
) -> Result<BTreeMap<String, usize>, CassieError> {
    decode_ivfflat_assignments(collect_scan(scan.map_err(CassieError::from)?)?, prefix)
}

fn decode_ivfflat_assignments(
    entries: Vec<(Vec<u8>, Vec<u8>)>,
    prefix: &[u8],
) -> Result<BTreeMap<String, usize>, CassieError> {
    entries
        .into_iter()
        .map(|(key, _)| {
            super::super::key_encoding::decode_ivfflat_membership_suffix(&key, prefix)
                .ok_or_else(|| CassieError::Parse("invalid IVFFlat membership key".to_string()))
        })
        .map(|entry| entry.map(|(list, id)| (id, list)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_reject_undecodable_key_when_loading_ivfflat_assignments() {
        // Arrange
        let prefix = super::super::super::key_encoding::ivfflat_membership_prefix(17, 3);
        let mut corrupt_key = prefix.clone();
        corrupt_key.extend_from_slice(b"truncated");

        // Act
        let error = decode_ivfflat_assignments(vec![(corrupt_key, Vec::new())], &prefix)
            .expect_err("undecodable key must fail the complete assignment load");

        // Assert
        assert!(error.to_string().contains("invalid IVFFlat membership key"));
    }

    #[test]
    fn should_propagate_scan_failure_when_loading_ivfflat_assignments() {
        // Arrange
        let prefix = super::super::super::key_encoding::ivfflat_membership_prefix(17, 3);
        let scan: cntryl_midge::MidgeResult<cntryl_midge::ScanIterator<'static>> = Err(
            cntryl_midge::MidgeError::Corruption("injected IVFFlat scan failure".to_string()),
        );

        // Act
        let error = load_ivfflat_assignments(scan, &prefix)
            .expect_err("scan failure must fail the complete assignment load");

        // Assert
        assert!(error.to_string().contains("injected IVFFlat scan failure"));
    }
}
