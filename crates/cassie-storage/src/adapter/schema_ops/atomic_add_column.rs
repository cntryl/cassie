use super::super::transactions::{ExpectedStorageValue, StorageMutation};
use super::super::{
    key_encoding, CassieError, DocumentWriteBatchOptions, DocumentWriteOp, FieldConstraint,
    FieldSchema, Midge, ProjectionMeta, RowSchema, Schema, StorageOverlay,
};
use super::PendingFieldAdd;

impl StorageOverlay {
    pub(crate) fn stage_untracked(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.changes.insert(
            key,
            StorageMutation {
                value: Some(value),
                ttl_seconds: None,
                expected: ExpectedStorageValue::Untracked,
            },
        );
    }
}

impl Midge {
    #[must_use]
    pub fn legacy_field_add_failure_injected() -> bool {
        super::super::FIELD_ADD_FAILPOINT.get() || super::super::FIELD_ADD_BACKFILL_FAILPOINT.get()
    }

    ///
    /// # Errors
    /// Returns an error when schema validation, backfill, or atomic publication fails.
    pub fn alter_collection_add_column_atomically<A: Clone>(
        &self,
        collection: &str,
        field: FieldSchema,
        default_value: Option<serde_json::Value>,
        constraints: &[FieldConstraint<A>],
        sequences: &[crate::catalog::SequenceMeta],
    ) -> Result<(), CassieError> {
        self.alter_collection_add_column_atomically_with_values(
            collection,
            field,
            default_value,
            None,
            constraints,
            sequences,
        )
    }

    /// # Errors
    /// Returns an error when schema validation, per-row backfill, or atomic publication fails.
    pub fn alter_collection_add_column_atomically_with_values<A: Clone>(
        &self,
        collection: &str,
        field: FieldSchema,
        default_value: Option<serde_json::Value>,
        per_row_values: Option<&std::collections::BTreeMap<String, serde_json::Value>>,
        constraints: &[FieldConstraint<A>],
        sequences: &[crate::catalog::SequenceMeta],
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        let write_gate = self.collection_write_gate(&collection);
        let _write_guard = write_gate.lock();
        let database = crate::catalog::relation_database_name(&collection)
            .unwrap_or_else(|| self.default_database.clone());
        let read_tx = self.begin_data_readonly_tx_for(&collection)?;
        let schema_key = Self::collection_schema_key(&collection);
        let schema_raw = read_tx
            .get(&schema_key)
            .map_err(CassieError::from)?
            .ok_or_else(|| CassieError::CollectionNotFound(collection.clone()))?;
        let mut schema: Schema = serde_json::from_slice(&schema_raw).map_err(|error| {
            CassieError::Parse(format!("invalid schema for '{collection}': {error}"))
        })?;
        if schema.fields.iter().any(|entry| entry.name == field.name) {
            return Err(CassieError::Unsupported(format!(
                "field '{0}' already exists on collection '{collection}'",
                field.name
            )));
        }
        let mut row_schema = Self::load_row_schema_from_tx(&read_tx, &collection)?
            .unwrap_or_else(|| RowSchema::from_schema(&schema));
        let field_name = field.name.clone();
        row_schema.add_field(field.clone())?;
        schema.fields.push(field);
        self.require_typed_keys_of_constraints(&row_schema, constraints)?;

        let mut overlay = StorageOverlay::default();
        overlay.stage_untracked(
            schema_key,
            serde_json::to_vec(&schema).map_err(|error| CassieError::Parse(error.to_string()))?,
        );
        overlay.stage_untracked(
            Self::row_schema_key(&collection),
            serde_json::to_vec(&row_schema)
                .map_err(|error| CassieError::Parse(error.to_string()))?,
        );
        let mut projection = Self::load_projection_metadata_from_tx(&read_tx, &collection)?
            .unwrap_or_else(|| ProjectionMeta::new(&collection, row_schema.schema_version));
        projection.schema_version = row_schema.schema_version;
        overlay.stage_untracked(
            Self::projection_key(&collection),
            serde_json::to_vec(&projection)
                .map_err(|error| CassieError::Parse(error.to_string()))?,
        );
        self.stage_add_column_constraints_and_sequences(
            &mut overlay,
            &collection,
            constraints,
            sequences,
        )?;

        let operations = self.prepare_add_column_backfill_operations(
            &collection,
            &field_name,
            default_value,
            per_row_values,
        )?;
        let no_document_changes = operations.is_empty();
        let target_generation = if no_document_changes {
            let current_generation = self.collection_generation(&collection)?;
            let target_generation = current_generation.saturating_add(1);
            overlay.stage_untracked(
                Self::collection_generation_key(&collection),
                target_generation.to_be_bytes().to_vec(),
            );
            let generations = (current_generation, target_generation);
            for (key, value) in self.carried_index_states(&read_tx, &collection, generations)? {
                overlay.stage_untracked(key, value);
            }
            Some(target_generation)
        } else {
            None
        };
        let mut writes = std::collections::BTreeMap::new();
        writes.insert(collection.clone(), operations);
        let mut options = DocumentWriteBatchOptions::buffered(self.write_options_buffered());
        options.data_database = Some(database);
        options.normalized_vector_collection = Some(collection.clone());
        if let Some(target_generation) = target_generation {
            let column_batch_debt =
                Self::column_batch_maintenance_debt_write(&collection, target_generation)?;
            let projection_hash_debt =
                Self::projection_hash_maintenance_debt_write(&collection, target_generation)?;
            options
                .additional_data_writes
                .push((column_batch_debt.0, Some(column_batch_debt.1)));
            options
                .additional_data_writes
                .push((projection_hash_debt.0, Some(projection_hash_debt.1)));
        }
        self.apply_document_write_batches_with_transactional_ddl_and_schema(
            &writes,
            &options,
            &overlay,
            &schema,
            &row_schema,
            constraints,
        )?;
        if let Some(target_generation) = target_generation {
            let _ = self.complete_column_batch_maintenance(&collection, target_generation, None);
            let _ = self.complete_projection_hash_maintenance(&collection, target_generation, 0);
        }
        Ok(())
    }

    fn stage_add_column_constraints_and_sequences<A: Clone>(
        &self,
        overlay: &mut StorageOverlay,
        collection: &str,
        constraints: &[FieldConstraint<A>],
        sequences: &[crate::catalog::SequenceMeta],
    ) -> Result<(), CassieError> {
        self.require_constraint_definitions(constraints)?;
        overlay.stage_untracked(
            Self::constraints_key(collection),
            serde_json::to_vec(constraints)
                .map_err(|error| CassieError::Parse(error.to_string()))?,
        );
        for sequence in sequences {
            let mut sequence = sequence.clone();
            sequence.name = self.canonical_collection_name(&sequence.name);
            overlay.stage_untracked(
                key_encoding::sequence_key(&sequence.name),
                serde_json::to_vec(&sequence)
                    .map_err(|error| CassieError::Parse(error.to_string()))?,
            );
        }
        Ok(())
    }

    fn prepare_add_column_backfill_operations(
        &self,
        collection: &str,
        field_name: &str,
        default_value: Option<serde_json::Value>,
        per_row_values: Option<&std::collections::BTreeMap<String, serde_json::Value>>,
    ) -> Result<Vec<DocumentWriteOp>, CassieError> {
        let mut operations = Vec::new();
        if per_row_values.is_some() || default_value.as_ref().is_some_and(|value| !value.is_null())
        {
            for batch in self.scan_documents_batched(collection, 256)? {
                for document in batch {
                    let mut payload = document.payload;
                    let object = payload.as_object_mut().ok_or_else(|| {
                        CassieError::InvalidVector("document must be object".to_string())
                    })?;
                    if object.contains_key(field_name) {
                        continue;
                    }
                    let value = per_row_values
                        .and_then(|values| values.get(&document.id))
                        .or(default_value.as_ref())
                        .ok_or_else(|| {
                            CassieError::Execution(format!(
                                "row '{}' has no value for added column '{field_name}'",
                                document.id
                            ))
                        })?;
                    object.insert(field_name.to_string(), value.clone());
                    operations.push(DocumentWriteOp::Put {
                        id: document.id,
                        payload,
                    });
                }
            }
        }
        Ok(operations)
    }

    ///
    /// # Errors
    /// Returns an error when pending field-add metadata cannot be read or the backfill cannot resume.
    pub fn resume_pending_field_add_matching(
        &self,
        collection: &str,
        field: &FieldSchema,
        default_value: Option<&serde_json::Value>,
    ) -> Result<bool, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let write_gate = self.collection_write_gate(&collection);
        let _write_guard = write_gate.lock();
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let Some(raw) = tx
            .get(&Self::field_add_operation_key(&collection, &field.name))
            .map_err(CassieError::from)?
        else {
            return Ok(false);
        };
        drop(tx);
        let pending = serde_json::from_slice::<PendingFieldAdd>(&raw)
            .map_err(|error| CassieError::Parse(format!("invalid field add operation: {error}")))?;
        if pending.field.name != field.name
            || pending.field.data_type != field.data_type
            || pending.field.nullable != field.nullable
            || pending.default_value.as_ref() != default_value
        {
            return Err(CassieError::Execution(format!(
                "ADD COLUMN retry for '{}' conflicts with the recorded pending definition",
                field.name
            )));
        }
        self.complete_field_add_data(&pending)?;
        self.clear_pending_field_add(&collection, &field.name)?;
        Ok(true)
    }

    ///
    /// # Errors
    /// Returns an error when pending field-add metadata cannot be read or decoded.
    pub fn has_pending_field_add(
        &self,
        collection: &str,
        field: &str,
    ) -> Result<bool, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        tx.get(&Self::field_add_operation_key(&collection, field))
            .map(|value| value.is_some())
            .map_err(CassieError::from)
    }
}
