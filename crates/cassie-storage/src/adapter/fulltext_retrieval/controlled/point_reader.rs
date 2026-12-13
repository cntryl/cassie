//! Repeated authoritative point reads of one relation within a statement.
//!
//! A heap relation resolves its canonical name, storage mode, row schema,
//! read transaction, decode plan and retained-size terms once, instead of
//! once per row. Column-store relations keep the ordinary per-read path.

use std::collections::HashSet;
use std::sync::Arc;

use super::{ControlledRetrievalDocument, HeapRowRead};
use crate::adapter::streaming_scans::{provisional_page_bytes, ProvisionalTerms};
use crate::adapter::{CassieError, DataReadTransaction, Midge, StorageRequestContext};
use crate::row_blob::{RowDecodePlan, RowSchema};

/// Point reads of one relation, with one projection, through a single
/// resolved read state.
pub struct RelationPointReader {
    midge: Arc<Midge>,
    collection: String,
    projection: Option<HashSet<String>>,
    heap: Option<HeapState>,
}

struct HeapState {
    tx: DataReadTransaction,
    schema: RowSchema,
    plan: RowDecodePlan,
    terms: ProvisionalTerms,
}

impl Midge {
    /// Opens repeated point reads of `collection` for the current statement.
    ///
    /// # Errors
    /// Returns a storage error when the relation metadata or read transaction
    /// cannot be opened.
    pub fn open_relation_point_reader(
        self: &Arc<Self>,
        collection: &str,
        projection: Option<HashSet<String>>,
    ) -> Result<RelationPointReader, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let heap = if self.collection_uses_column_store(&collection)? {
            None
        } else {
            let schema = self.row_schema(&collection)?;
            let mut terms = None;
            provisional_page_bytes(&mut terms, &schema, projection.as_ref(), false, 0, 0)?;
            let terms = terms.ok_or_else(|| {
                CassieError::Execution("point reader size terms were not resolved".to_owned())
            })?;
            Some(HeapState {
                plan: RowDecodePlan::new(&schema, projection.as_ref(), false),
                terms,
                tx: self.begin_data_readonly_tx_for(&collection)?,
                schema,
            })
        };
        Ok(RelationPointReader {
            midge: Arc::clone(self),
            collection,
            projection,
            heap,
        })
    }
}

impl RelationPointReader {
    /// Reads one row, projected to the reader's projection when it has one.
    ///
    /// # Errors
    /// Returns an interruption, resource-limit, decode or storage error.
    pub fn read(
        &self,
        id: &str,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<ControlledRetrievalDocument>, CassieError> {
        controls.check_interruption()?;
        let Some(heap) = &self.heap else {
            return self.midge.get_retrieval_document_projecting(
                &self.collection,
                id,
                self.projection.as_ref(),
                controls,
            );
        };
        let hooks = heap.tx.value_hooks();
        self.midge.read_row_store_document_with(
            &HeapRowRead {
                tx: &heap.tx,
                collection: &self.collection,
                row_schema: &heap.schema,
                id,
            },
            controls,
            |raw_key_bytes, raw_value_bytes| {
                provisional_page_bytes(
                    &mut Some(heap.terms),
                    &heap.schema,
                    self.projection.as_ref(),
                    false,
                    raw_key_bytes,
                    raw_value_bytes,
                )
            },
            |raw| {
                heap.plan
                    .decode(raw, &hooks.decode_json)
                    .map_err(Into::into)
            },
        )
    }
}
