use super::{CassieError, Midge, NormalizedVectorRecord, VectorIndexRecord, VectorIndexState};

impl Midge {
    /// Builds and publishes vector metadata after its sidecars are complete.
    ///
    /// # Errors
    /// Returns a storage or vector validation error.
    pub fn put_vector_index(&self, metadata: VectorIndexRecord) -> Result<(), CassieError> {
        let metadata = self.prepare_vector_index_sidecars(metadata)?;
        self.write_vector_index_metadata(&metadata)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub(in crate::adapter) fn prepare_vector_index_sidecars(
        &self,
        mut metadata: crate::embeddings::VectorIndexRecord,
    ) -> Result<VectorIndexRecord, CassieError> {
        let requested_collection = metadata.collection.clone();
        metadata.collection = self.canonical_collection_name(&metadata.collection);
        let records = self.vector_records_by_row(&metadata)?;
        let state = match metadata.metadata.index_type {
            crate::embeddings::VectorIndexType::Hnsw => VectorIndexState {
                built_generation: 0,
                hnsw_graph: Some(Self::build_hnsw_graph_from_records(
                    &metadata,
                    records.clone(),
                )),
                ivfflat_training: None,
            },
            crate::embeddings::VectorIndexType::IvfFlat => VectorIndexState {
                built_generation: 0,
                hnsw_graph: None,
                ivfflat_training: Some(Self::build_ivfflat_training_from_records(
                    &metadata, &records,
                )),
            },
            crate::embeddings::VectorIndexType::BruteForce => VectorIndexState::default(),
        };
        metadata.metadata.hnsw_graph = None;
        metadata.metadata.ivfflat_training = None;
        let mut stored_records = records;
        for record in &mut stored_records {
            record.collection.clone_from(&requested_collection);
        }
        self.write_initial_vector_index_sidecars(&metadata, &stored_records, &state)?;
        Ok(metadata)
    }

    /// The vectors that `index` covers, for a statement that builds the whole
    /// index. Only one decoded row is held beside them.
    pub(super) fn vector_records_by_row(
        &self,
        index: &VectorIndexRecord,
    ) -> Result<Vec<NormalizedVectorRecord>, CassieError> {
        let mut records = Vec::new();
        self.visit_table_rows(&index.collection, |row| {
            records.extend(Self::normalized_vector_record_from_value(
                &index.collection,
                &index.field,
                &row.id,
                index.metadata.dimensions,
                index.metadata.metric,
                row.payload.get(&index.field),
            )?);
            Ok::<_, CassieError>(())
        })?;
        Ok(records)
    }
}
