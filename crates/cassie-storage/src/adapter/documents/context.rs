use std::collections::{BTreeMap, BTreeSet};

use super::{DocumentWriteBatchOptions, DocumentWriteBatchReport};
use crate::adapter::vector_indexes::VectorBatchWork;
use crate::adapter::verification::CommittedHashes;
use crate::adapter::{
    collect_scan, CassieError, DataReadTransaction, FieldConstraint, IndexKind, IndexMeta, Midge,
    Query, RowSchema, Schema, TransactionMode,
};

pub(super) struct DocumentWriteBatchContext<A = ()> {
    pub(super) schema: Schema,
    pub(super) row_schema: RowSchema,
    pub(super) target_generation: u64,
    pub(super) uses_column_store: bool,
    pub(super) vector_indexes: Vec<crate::embeddings::VectorIndexRecord>,
    pub(super) vector_fields: Vec<String>,
    pub(super) unique_constraints: Vec<FieldConstraint<A>>,
    pub(super) unique_scalar_indexes: Vec<IndexMeta>,
    pub(super) scalar_indexes: Vec<IndexMeta>,
    pub(super) time_series_indexes: Vec<IndexMeta>,
    pub(super) fulltext_indexes: Vec<IndexMeta>,
    pub(super) has_column_index: bool,
    pub(super) needs_existing_payload: bool,
    /// Set when the commit of the rows can publish current hashes.
    pub(super) committed_hashes: Option<CommittedHashes>,
}

impl<A> DocumentWriteBatchContext<A> {
    pub(super) fn can_defer_hash_only(&self) -> bool {
        !self.uses_column_store
            && !self.has_column_index
            && self.fulltext_indexes.is_empty()
            && self.vector_indexes.is_empty()
    }
}

impl Midge {
    pub(super) fn document_write_batch_context_with_schema_override<A: Clone>(
        &self,
        collection: &str,
        options: &DocumentWriteBatchOptions,
        schema_override: Option<(&Schema, &RowSchema, &[FieldConstraint<A>])>,
    ) -> Result<DocumentWriteBatchContext<A>, CassieError> {
        let mut context = self.document_write_batch_context(collection, options)?;
        if let Some((schema, row_schema, constraints)) = schema_override {
            context.schema = schema.clone();
            context.row_schema = row_schema.clone();
            context.unique_constraints = crate::catalog::single_column_keys(constraints);
        }
        if options.publishes_hashes() && !self.has_staged_transactional_ddl_scope() {
            context.committed_hashes = self.committed_hashes(collection);
        }
        Ok(context)
    }

    pub(super) fn document_write_batch_context<A: Clone>(
        &self,
        collection: &str,
        options: &DocumentWriteBatchOptions,
    ) -> Result<DocumentWriteBatchContext<A>, CassieError> {
        let canonical = self.canonical_collection_name(collection);
        let database = crate::catalog::relation_database_name(&canonical)
            .unwrap_or_else(|| self.default_database.clone());
        let missing_collection = || CassieError::CollectionNotFound(collection.to_owned());
        // Validation and physical storage mode already use current metadata.
        let current = self
            .begin_database_adapter_tx(&database, TransactionMode::ReadOnly)
            .map_err(|_| missing_collection())?;
        let current_descriptor = Self::load_row_schema_from_tx(&current, &canonical);
        let schema = current_descriptor
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map(RowSchema::active_schema)
            .or_else(|| Self::legacy_collection_schema_from_tx(&current, &canonical))
            .ok_or_else(missing_collection)?;

        // RR combines a current encoding descriptor with retained metadata.
        // RC uses the statement's descriptor when a statement read is installed.
        let statement = self.statement_data_read(&database);
        let metadata = statement.as_deref().unwrap_or(&current);
        let row_schema = if statement
            .as_ref()
            .is_none_or(DataReadTransaction::uses_current_descriptors)
        {
            current_descriptor?.unwrap_or_else(|| RowSchema::from_schema(&schema))
        } else {
            Self::row_schema_from_descriptor_tx(metadata, &canonical)?
        };
        let target_generation =
            Self::load_collection_generation_from_tx(metadata, &canonical)?.saturating_add(1);
        let uses_column_store = Self::collection_metadata_from_tx(&current, &canonical)?
            .is_some_and(|meta| meta.storage_mode.uses_column_store_storage());
        let vector_indexes = Self::collection_vector_index_definitions_in_tx(metadata, &canonical)?;
        let vector_fields = vector_indexes
            .iter()
            .map(|index| index.field.clone())
            .collect::<Vec<_>>();
        let mut indexes = Self::decode_index_definitions(collect_scan(
            metadata
                .scan(&Query::new().prefix(Self::index_collection_prefix(&canonical).into()))
                .map_err(CassieError::from)?,
        )?)?;
        indexes.retain(|index| index.collection == canonical);
        let scalar_indexes = indexes
            .iter()
            .filter(|index| index.kind == IndexKind::Scalar && !index.is_outdated())
            .cloned()
            .collect::<Vec<_>>();
        let unique_scalar_indexes = indexes
            .iter()
            .filter(|index| index.kind == IndexKind::Scalar && index.unique && !index.is_outdated())
            .cloned()
            .collect::<Vec<_>>();
        for index in &unique_scalar_indexes {
            self.require_current_jsonb_unique_index(index, &row_schema)?;
        }
        let time_series_indexes = indexes
            .iter()
            .filter(|index| index.kind == IndexKind::TimeSeries)
            .cloned()
            .collect::<Vec<_>>();
        let fulltext_indexes = indexes
            .iter()
            .filter(|index| index.kind == IndexKind::FullText)
            .cloned()
            .collect::<Vec<_>>();
        let constraints = crate::catalog::single_column_keys(&Self::load_constraints_from_tx(
            metadata, &canonical,
        )?);
        let constraints = cassie_sql::declarations::rebind_field_constraints::<A>(constraints);
        let needs_existing_payload = !constraints.is_empty()
            || !unique_scalar_indexes.is_empty()
            || !scalar_indexes.is_empty()
            || !time_series_indexes.is_empty()
            || !options.rollup_change_fields.is_empty();
        Ok(DocumentWriteBatchContext {
            schema,
            row_schema,
            target_generation,
            uses_column_store,
            vector_indexes,
            vector_fields,
            unique_constraints: constraints,
            unique_scalar_indexes,
            scalar_indexes,
            time_series_indexes,
            fulltext_indexes,
            has_column_index: indexes.iter().any(|index| index.kind == IndexKind::Column),
            needs_existing_payload,
            committed_hashes: None,
        })
    }
}

#[derive(Default)]
pub(super) struct PreparedDocumentWriteBatches {
    pub(super) reports: BTreeMap<String, DocumentWriteBatchReport>,
    /// The changed collections and whether each can defer hash-only maintenance.
    pub(super) changed_collections: Vec<(String, bool)>,
    pub(super) vector: VectorBatchWork,
    pub(super) fulltext_indexes_by_collection: BTreeMap<String, Vec<IndexMeta>>,
    /// The changed collections that have a column index.
    pub(super) column_indexed: BTreeSet<String>,
    /// The hashes before this write, of the tables whose hashes it publishes.
    pub(super) committed_hashes: BTreeMap<String, CommittedHashes>,
}

pub(super) struct ExistingDocumentState {
    pub(super) payload: Option<serde_json::Value>,
    pub(super) row_exists: bool,
    pub(super) legacy_exists: bool,
}
