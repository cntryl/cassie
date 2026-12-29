//! Repeated authoritative point reads of one relation within a statement.
//!
//! A heap relation resolves its canonical name, storage mode, row schema,
//! read transaction and retained-size terms once, instead of once per row.
//! Its document plan is prepared only on the first actual document decode.
//! Column-store relations keep the ordinary per-read path.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use cassie_core::request::RequestMemoryReservation;

use super::{ControlledRetrievalDocument, HeapRowRead};
use crate::adapter::streaming_scans::{
    provisional_page_bytes, LaneProof, ProvenValue, ProvisionalTerms,
};
use crate::adapter::{CassieError, DataReadTransaction, Midge, StorageRequestContext};
use crate::row_blob::{RowDecodePlan, RowSchema};

#[cfg(test)]
thread_local! {
    static POINT_PLANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn build_plan(schema: &RowSchema, projection: Option<&HashSet<String>>) -> RowDecodePlan {
    #[cfg(test)]
    POINT_PLANS.with(|count| count.set(count.get() + 1));
    RowDecodePlan::new(schema, projection, false)
}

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
    plan: OnceLock<RowDecodePlan>,
    terms: ProvisionalTerms,
    /// For a whole-row reader, the frames it can decode without the JSON document.
    proof: Option<LaneProof>,
}

/// One row read by [`RelationPointReader::read_typed`].
pub enum PointRow {
    /// Every stored field, in stored order, as its typed lane would hold it.
    /// The document path would name exactly these fields with these values.
    Proven {
        names: Arc<[String]>,
        values: Vec<ProvenValue>,
        memory: RequestMemoryReservation,
    },
    /// A row outside the proof, decoded as [`RelationPointReader::read`] does.
    Document(ControlledRetrievalDocument),
}

enum Decoded {
    Proven(Vec<ProvenValue>),
    Document(serde_json::Value),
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
            provisional_page_bytes(&mut terms, &schema, projection.as_ref(), false, 0, 0_usize)?;
            let terms = terms.ok_or_else(|| {
                CassieError::Execution("point reader size terms were not resolved".to_owned())
            })?;
            let proof = if projection.is_none() {
                let every = schema
                    .fields
                    .iter()
                    .map(|field| field.normalized_name.clone())
                    .collect::<HashSet<_>>();
                LaneProof::resolve_plain(&schema, &every)
            } else {
                None
            };
            Some(HeapState {
                proof,
                plan: OnceLock::new(),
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
    fn document_plan<'a>(&self, heap: &'a HeapState) -> &'a RowDecodePlan {
        heap.plan
            .get_or_init(|| build_plan(&heap.schema, self.projection.as_ref()))
    }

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
            |raw_key_bytes, raw_value| {
                provisional_page_bytes(
                    &mut Some(heap.terms),
                    &heap.schema,
                    self.projection.as_ref(),
                    false,
                    raw_key_bytes,
                    raw_value,
                )
            },
            |raw| {
                self.document_plan(heap)
                    .decode(raw, &hooks.decode_json)
                    .map_err(Into::into)
            },
        )
    }

    /// The stored names, in stored order, of every row [`Self::read_typed`]
    /// may return as [`PointRow::Proven`], or `None` when it returns none.
    #[must_use]
    pub fn proven_names(&self) -> Option<&Arc<[String]>> {
        self.heap.as_ref()?.proof.as_ref().map(LaneProof::names)
    }

    /// Reads one row as [`Self::read`] does, but hands a whole row whose
    /// stored frame the lane proof covers back as typed values instead of a
    /// JSON document. Storage work, its reservation and its errors are those
    /// of [`Self::read`].
    ///
    /// # Errors
    /// Returns an interruption, resource-limit, decode or storage error.
    pub fn read_typed(
        &self,
        id: &str,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<PointRow>, CassieError> {
        let Some((heap, proof)) = self
            .heap
            .as_ref()
            .and_then(|heap| heap.proof.as_ref().map(|proof| (heap, proof)))
        else {
            return Ok(self.read(id, controls)?.map(PointRow::Document));
        };
        controls.check_interruption()?;
        let hooks = heap.tx.value_hooks();
        let target = HeapRowRead {
            tx: &heap.tx,
            collection: &self.collection,
            row_schema: &heap.schema,
            id,
        };
        let read = self.midge.read_row_store_with(
            &target,
            controls,
            |raw_key_bytes, raw_value| {
                provisional_page_bytes(
                    &mut Some(heap.terms),
                    &heap.schema,
                    None,
                    false,
                    raw_key_bytes,
                    raw_value,
                )
            },
            |raw| match proof.decode_row(raw) {
                Some(values) => Ok(Decoded::Proven(values)),
                None => self
                    .document_plan(heap)
                    .decode(raw, &hooks.decode_json)
                    .map(Decoded::Document)
                    .map_err(Into::into),
            },
        )?;
        Ok(read.map(|(decoded, memory)| match decoded {
            Decoded::Proven(values) => PointRow::Proven {
                names: Arc::clone(proof.names()),
                values,
                memory,
            },
            Decoded::Document(payload) => PointRow::Document(ControlledRetrievalDocument {
                document: crate::adapter::DocumentRef {
                    id: id.to_owned(),
                    payload,
                },
                memory,
            }),
        }))
    }
}

#[cfg(test)]
#[path = "point_reader_tests.rs"]
mod tests;
