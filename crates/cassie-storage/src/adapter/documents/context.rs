use std::collections::BTreeMap;

use super::{DocumentWriteBatchReport, FieldConstraint, IndexMeta, RowSchema, Schema};
use crate::adapter::vector_indexes::VectorBatchWork;

pub(super) struct DocumentWriteBatchContext<A = ()> {
    pub(super) schema: Schema,
    pub(super) row_schema: RowSchema,
    pub(super) target_generation: u64,
    pub(super) uses_column_store: bool,
    pub(super) vector_indexes: Vec<crate::embeddings::VectorIndexRecord>,
    pub(super) vector_fields: Vec<String>,
    pub(super) unique_constraints: Vec<FieldConstraint<A>>,
    pub(super) unique_scalar_indexes: Vec<IndexMeta>,
    pub(super) scalar_indexes: Vec<super::IndexMeta>,
    pub(super) time_series_indexes: Vec<super::IndexMeta>,
    pub(super) fulltext_indexes: Vec<super::IndexMeta>,
    pub(super) needs_existing_payload: bool,
}

#[derive(Default)]
pub(super) struct PreparedDocumentWriteBatches {
    pub(super) reports: BTreeMap<String, DocumentWriteBatchReport>,
    pub(super) changed_collections: Vec<String>,
    pub(super) vector: VectorBatchWork,
    pub(super) fulltext_indexes_by_collection: BTreeMap<String, Vec<IndexMeta>>,
}

pub(super) struct ExistingDocumentState {
    pub(super) payload: Option<serde_json::Value>,
    pub(super) row_exists: bool,
    pub(super) legacy_exists: bool,
}
