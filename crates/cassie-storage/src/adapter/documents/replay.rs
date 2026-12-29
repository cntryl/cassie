use super::super::{CassieError, Midge};
use super::{
    DocumentWriteBatchOptions, DocumentWriteBatchReport, DocumentWriteOp, ReplayBatchCommit,
};

pub type CollectionTruncateRange = (Vec<u8>, Vec<u8>);

impl DocumentWriteBatchOptions {
    /// Build the same checkpoint and ledger writes for direct adapter callers
    /// and for the engine, which owns post-commit maintenance.
    #[doc(hidden)]
    #[must_use]
    pub fn for_replay(
        commit: cntryl_midge::WriteOptions,
        replay: ReplayBatchCommit,
        rollup_change_fields: Vec<String>,
        record_rollup_maintenance_debt: bool,
    ) -> Self {
        let mut options = Self::buffered(commit);
        options.replay = Some(replay);
        options.rollup_change_fields = rollup_change_fields;
        options.record_rollup_maintenance_debt = record_rollup_maintenance_debt;
        options
    }

    /// Names the event whose row repeats a unique key, as a refused replay
    /// batch does. A replay has one write for each new event, in their order.
    pub(super) fn name_replayed_event(&self, write: usize, error: CassieError) -> CassieError {
        let event = self
            .replay
            .as_ref()
            .and_then(|replay| replay.new_event_ids.get(write));
        match (event, error) {
            (
                Some(event),
                CassieError::UniqueViolation {
                    column, constraint, ..
                },
            ) => CassieError::diagnostic(
                "23505",
                format!(
                    "event '{event}': unique constraint failed for '{column}' \
                     (duplicate key value violates unique constraint '{constraint}')"
                ),
            ),
            (_, error) => error,
        }
    }
}

impl Midge {
    /// Deletes the rows `ids` of `collection` in one commit.
    ///
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn delete_documents(
        &self,
        collection: &str,
        ids: impl IntoIterator<Item = String>,
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        let ops = ids
            .into_iter()
            .map(|id| DocumentWriteOp::Delete { id })
            .collect::<Vec<_>>();
        if ops.is_empty() {
            return Ok(());
        }
        self.apply_document_write_batch(&collection, ops)?;
        Ok(())
    }

    /// Returns the bounded key ranges owned by a collection.
    ///
    /// # Errors
    /// Returns an error if collection metadata cannot be read.
    pub fn collection_truncate_ranges(
        &self,
        collection: &str,
    ) -> Result<Vec<CollectionTruncateRange>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let row_schema = self.row_schema(&collection)?;
        let mut prefixes = vec![
            crate::adapter::key_encoding::row_prefix(row_schema.relation_id),
            crate::adapter::key_encoding::column_store_collection_prefix(row_schema.relation_id),
            crate::adapter::key_encoding::column_batch_collection_prefix(row_schema.relation_id),
            crate::adapter::key_encoding::scalar_index_collection_prefix(row_schema.relation_id),
            crate::adapter::key_encoding::time_series_index_collection_prefix(
                row_schema.relation_id,
            ),
            crate::adapter::key_encoding::fulltext_index_collection_prefix(row_schema.relation_id),
            crate::adapter::key_encoding::normalized_vector_collection_prefix(
                row_schema.relation_id,
            ),
            crate::adapter::key_encoding::vector_index_collection_prefix(&collection),
            crate::adapter::key_encoding::vector_index_state_prefix(row_schema.relation_id),
            crate::adapter::key_encoding::unique_constraint_reservation_prefix(&collection),
            crate::adapter::key_encoding::unique_index_reservation_prefix(&collection),
            crate::adapter::key_encoding::generated_unique_index_reservations_prefix(&collection),
            crate::adapter::key_encoding::doc_prefix(&collection),
            crate::adapter::key_encoding::row_hash_prefix(&collection),
            crate::adapter::key_encoding::range_hash_prefix(&collection),
            crate::adapter::key_encoding::root_hash_key(&collection),
            crate::adapter::key_encoding::cardinality_key(&collection),
            // The events that were replayed into these rows (#2030).
            crate::adapter::key_encoding::projection_event_prefix(&collection),
        ];
        prefixes.sort();
        prefixes.dedup();
        let hash_debt = Self::maintenance_debt_key(
            &collection,
            crate::adapter::maintenance::PROJECTION_HASH_ARTIFACT,
        );
        let mut hash_debt_end = hash_debt.clone();
        hash_debt_end.push(0);
        Ok(prefixes
            .into_iter()
            .map(|start| {
                let end = cntryl_lexkey::LexKey::prefix_end(&start);
                (start, end)
            })
            .chain(std::iter::once((hash_debt, hash_debt_end)))
            .collect())
    }

    /// Installs a committed row for replay and durability probes.
    ///
    /// # Errors
    /// Returns validation, encoding, or native transaction failures.
    #[cfg(all(
        feature = "replay-benchmark-observation",
        any(test, feature = "storage-test-hooks")
    ))]
    #[doc(hidden)]
    pub fn inject_committed_document_for_test(
        &self,
        collection: &str,
        id: &str,
        payload: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        let row_schema = self.row_schema(&collection)?;
        let schema = self
            .collection_schema(&collection)
            .ok_or_else(|| CassieError::CollectionNotFound(collection.clone()))?;
        let value_hooks = self.value_hooks();
        Self::validate_document(&schema, payload, &value_hooks)?;
        let encoded = crate::row_blob::encode_row(&row_schema, payload)?;
        let context = self.document_write_batch_context::<()>(
            &collection,
            &DocumentWriteBatchOptions::buffered(self.write_options_buffered()),
        )?;
        let mut tx = self.begin_data_rw_tx_for(&collection)?;
        tx.put(Self::row_key(row_schema.relation_id, id), encoded, None)
            .map_err(CassieError::from)?;
        Self::sync_unique_reservations_for_document(
            &mut tx,
            &collection,
            &context,
            id,
            None,
            Some(payload),
        )?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    ///
    /// # Errors
    /// Returns an error if replay validation, writes, or commit fails.
    pub fn apply_projection_replay_batch(
        &self,
        collection: &str,
        operations: Vec<DocumentWriteOp>,
        replay: ReplayBatchCommit,
        commit: cntryl_midge::WriteOptions,
        rollup_change_fields: Vec<String>,
        record_rollup_maintenance_debt: bool,
    ) -> Result<DocumentWriteBatchReport, CassieError> {
        let options = DocumentWriteBatchOptions::for_replay(
            commit,
            replay,
            rollup_change_fields,
            record_rollup_maintenance_debt,
        );
        self.apply_document_write_batch_with_options(collection, operations, &options)
    }
}
