//! Operation views and request-owned storage preparation.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::mem::size_of;

use super::super::vector_indexes::VectorFieldWrites;
use super::{CassieError, DocumentWriteBatchContext, Midge, RowSchema};
use crate::adapter::{NativePublicationControlScope, QueryMemoryReservation};
use crate::embeddings::{NormalizedVectorRecord, VectorIndexRecord};
use cassie_core::types::packed_document::PackedDocument;

#[derive(Debug, Clone)]
pub enum DocumentWriteOp {
    Put {
        id: String,
        payload: serde_json::Value,
    },
    Delete {
        id: String,
    },
}

#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub enum DocumentWriteRef<'a> {
    Put {
        id: &'a str,
        payload: DocumentPayload<'a>,
    },
    Delete {
        id: &'a str,
    },
}

/// The document of one write, unpacked only while the write is at work on it.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub enum DocumentPayload<'a> {
    Value(&'a serde_json::Value),
    Packed(&'a PackedDocument),
}

impl<'a> DocumentPayload<'a> {
    pub(super) fn open(self) -> Result<OpenPayload<'a>, CassieError> {
        let (value, memory) = match self {
            Self::Value(value) => (Cow::Borrowed(value), None),
            Self::Packed(packed) => {
                let memory = NativePublicationControlScope::current_request_controls()
                    .map(|request| request.reserve_query_memory(packed.unpacked_bytes()))
                    .transpose()?;
                (Cow::Owned(packed.unpack()), memory)
            }
        };
        Ok(OpenPayload {
            value,
            _memory: memory,
        })
    }
}

pub(super) struct OpenPayload<'a> {
    // Keep the lease while Rust drops the preceding value.
    pub(super) value: Cow<'a, serde_json::Value>,
    _memory: Option<QueryMemoryReservation>,
}

pub(super) trait AsDocumentWrite {
    fn as_document_write(&self) -> DocumentWriteRef<'_>;
}

impl AsDocumentWrite for DocumentWriteOp {
    fn as_document_write(&self) -> DocumentWriteRef<'_> {
        match self {
            Self::Put { id, payload } => DocumentWriteRef::Put {
                id,
                payload: DocumentPayload::Value(payload),
            },
            Self::Delete { id } => DocumentWriteRef::Delete { id },
        }
    }
}

impl AsDocumentWrite for DocumentWriteRef<'_> {
    fn as_document_write(&self) -> DocumentWriteRef<'_> {
        *self
    }
}

#[derive(Debug)]
pub(super) struct PreparedWrite<'a> {
    pub(super) id: &'a str,
    pub(super) row_blob: Option<Vec<u8>>,
    pub(super) payload: Option<DocumentPayload<'a>>,
    pub(super) normalized_records: Vec<NormalizedVectorRecord>,
}

pub(super) struct PreparedWrites<'a> {
    pub(super) rows: Vec<PreparedWrite<'a>>,
    _memory: Option<QueryMemoryReservation>,
}

type CanonicalWrites<'a, W> = BTreeMap<String, Vec<&'a [W]>>;

impl Midge {
    pub(super) fn canonicalize_document_writes<'a, W: AsDocumentWrite>(
        &self,
        writes: &'a BTreeMap<String, Vec<W>>,
    ) -> Result<(CanonicalWrites<'a, W>, Option<QueryMemoryReservation>), CassieError> {
        let request = NativePublicationControlScope::current_request_controls();
        let mut memory = request
            .as_ref()
            .map(|request| request.reserve_query_memory(0))
            .transpose()?;
        let mut canonical = CanonicalWrites::new();
        for (collection, operations) in writes {
            if let Some(request) = request.as_ref() {
                request.check_interruption()?;
            }
            let canonical_name = self.canonical_collection_name(collection);
            if let Some(memory) = memory.as_mut() {
                memory.try_grow(canonical_name.len().saturating_mul(4).saturating_add(576))?;
            }
            let grouped = canonical.entry(canonical_name).or_default();
            if operations.is_empty() {
                continue;
            }
            if let Some(memory) = memory.as_mut() {
                cassie_core::request::accounted::allocation::grow_vec(grouped, 1, memory)?;
            } else {
                grouped.try_reserve(1).map_err(|error| allocate(&error))?;
            }
            grouped.push(operations.as_slice());
        }
        Ok((canonical, memory))
    }

    pub(super) fn prepare_document_writes<'a, A, W: AsDocumentWrite>(
        collection: &str,
        groups: &[&'a [W]],
        context: &DocumentWriteBatchContext<A>,
        value_hooks: &crate::adapter::StorageValueHooks,
    ) -> Result<PreparedWrites<'a>, CassieError> {
        let request = NativePublicationControlScope::current_request_controls();
        let entries = groups.iter().try_fold(0usize, |entries, group| {
            entries.checked_add(group.len()).ok_or_else(overflow)
        })?;
        let bytes = entries
            .checked_mul(size_of::<PreparedWrite<'_>>())
            .ok_or_else(overflow)?;
        let mut memory = request
            .as_ref()
            .map(|request| request.reserve_query_memory(bytes))
            .transpose()?;
        let mut prepared = Vec::new();
        prepared
            .try_reserve_exact(entries)
            .map_err(|error| allocate(&error))?;
        if prepared.capacity() > entries {
            return Err(overflow());
        }
        for operation in groups.iter().flat_map(|group| group.iter()) {
            if let Some(request) = request.as_ref() {
                request.check_interruption()?;
            }
            match operation.as_document_write() {
                DocumentWriteRef::Put {
                    id,
                    payload: source,
                } => {
                    let open = source.open()?;
                    let payload = open.value.as_ref();
                    super::super::row_id::reject_nul_row_id(id)?;
                    Self::validate_document(&context.schema, payload, value_hooks)?;
                    let row_blob = if context.uses_column_store {
                        None
                    } else {
                        // Retained bytes follow the prepared blob. Temporary
                        // field encodings and assembly buffers are charged
                        // before encoding against the same request.
                        let scratch_bytes = write_scratch_bytes(&context.row_schema, payload)?;
                        let scratch = memory
                            .as_ref()
                            .map(|memory| memory.try_sibling(scratch_bytes))
                            .transpose()?;
                        let blob = super::super::encode_row(&context.row_schema, payload)?;
                        if let (Some(memory), Some(mut scratch)) = (memory.as_mut(), scratch) {
                            scratch.try_grow(blob.capacity().saturating_sub(scratch.bytes()))?;
                            scratch.shrink_to(blob.capacity());
                            memory.absorb(scratch);
                        }
                        Some(blob)
                    };
                    let normalized_records = prepare_normalized_records(
                        collection,
                        id,
                        payload,
                        context,
                        memory.as_mut(),
                    )?;
                    prepared.push(PreparedWrite {
                        id,
                        row_blob,
                        payload: Some(source),
                        normalized_records,
                    });
                }
                DocumentWriteRef::Delete { id } => {
                    prepared.push(PreparedWrite {
                        id,
                        row_blob: None,
                        payload: None,
                        normalized_records: Vec::new(),
                    });
                }
            }
        }
        Ok(PreparedWrites {
            rows: prepared,
            _memory: memory,
        })
    }
}

fn prepare_normalized_records<A>(
    collection: &str,
    id: &str,
    payload: &serde_json::Value,
    context: &DocumentWriteBatchContext<A>,
    mut memory: Option<&mut QueryMemoryReservation>,
) -> Result<Vec<NormalizedVectorRecord>, CassieError> {
    let mut records = Vec::new();
    for index in &context.vector_indexes {
        let value = payload.get(&index.field);
        if value.is_none_or(serde_json::Value::is_null) {
            continue;
        }
        if let Some(memory) = memory.as_deref_mut() {
            // The numeric conversion and normalized row overlap during
            // preparation. Commit's own output deltas are admitted separately.
            let vector = index
                .metadata
                .dimensions
                .checked_mul(2 * size_of::<f32>())
                .ok_or_else(overflow)?;
            memory.try_grow(
                vector
                    .saturating_add(4 * size_of::<NormalizedVectorRecord>())
                    .saturating_add(id.len() + collection.len() + index.field.len()),
            )?;
        }
        if let Some(record) = Midge::normalized_vector_record_from_value(
            collection,
            &index.field,
            id,
            index.metadata.dimensions,
            index.metadata.metric,
            value,
        )? {
            records.push(record);
        }
    }
    Ok(records)
}

pub(super) struct CanonicalIndexPayload<'a> {
    // Keep the lease while Rust drops the preceding payload field.
    pub(super) payload: Cow<'a, serde_json::Value>,
    _memory: Option<QueryMemoryReservation>,
}

impl<'a> CanonicalIndexPayload<'a> {
    pub(super) fn borrowed(payload: &'a serde_json::Value) -> Self {
        Self {
            payload: Cow::Borrowed(payload),
            _memory: None,
        }
    }
}

pub(super) fn prepare_index_payload<'a>(
    schema: &RowSchema,
    payload: &'a serde_json::Value,
) -> Result<CanonicalIndexPayload<'a>, CassieError> {
    use cassie_core::request::accounted::json::retained_bytes;
    use cassie_core::request::accounted::retained::{add, mul};
    use cassie_core::types::DataType;

    let request = NativePublicationControlScope::current_request_controls();
    // The index carrier's transformed fields may overlap with the copy of the
    // entire row. Simple integer and text fields reuse the proposed payload.
    let mut transformed = 0;
    for field in schema.fields.iter().filter(|field| !field.retired) {
        if let Some(request) = request.as_ref() {
            request.check_interruption()?;
        }
        let Some(value) = payload.get(&field.name) else {
            continue;
        };
        let field_bytes = match field.data_type.flattened() {
            DataType::Float if value.as_number().is_some_and(|number| !number.is_f64()) => 64,
            DataType::Bytea | DataType::Char { .. } => match value.as_str() {
                Some(text) => add(mul(text.len(), 3)?, 64)?,
                None => continue,
            },
            DataType::Uuid
            | DataType::Date
            | DataType::Time
            | DataType::Timestamp
            | DataType::Extended(_)
                if value.is_string() =>
            {
                add(value.as_str().map_or(0, str::len), 128)?
            }
            _ => continue,
        };
        let directory = 8 * size_of::<(String, serde_json::Value)>();
        transformed = add(
            transformed,
            add(add(directory, field.name.len())?, field_bytes)?,
        )?;
    }
    if transformed == 0 {
        return Ok(CanonicalIndexPayload::borrowed(payload));
    }
    let memory = request
        .as_ref()
        .map(|request| {
            let row_copy = retained_bytes(payload)?;
            let sorted_fields = mul(schema.fields.len(), 4 * size_of::<usize>())?;
            request.reserve_query_memory(add(add(row_copy, sorted_fields)?, transformed)?)
        })
        .transpose()?;
    let canonical = super::super::scalar_indexes::scalar_index_canonical_payload(schema, payload);
    Ok(CanonicalIndexPayload {
        payload: canonical,
        _memory: memory,
    })
}

#[cfg(test)]
#[path = "prepare_tests.rs"]
mod index_payload_tests;

fn allocate(error: &std::collections::TryReserveError) -> CassieError {
    CassieError::ResourceLimit(format!("unable to allocate write preparation: {error}"))
}

fn overflow() -> CassieError {
    CassieError::ResourceLimit("write preparation memory accounting overflow".to_owned())
}

// The CRB1 encoder holds field encodings, a field pointer/directory, two
// bitmaps, and overlapping payload/output growth. Bound that one-row scratch
// separately from the compact blob retained for publication.
fn write_scratch_bytes(
    schema: &RowSchema,
    payload: &serde_json::Value,
) -> Result<usize, CassieError> {
    use cassie_core::request::accounted::json::retained_bytes;
    use cassie_core::request::accounted::retained::{add, serialized_json_bytes};
    use cassie_core::types::DataType;

    let max_field = schema
        .fields
        .iter()
        .map(|field| field.field_id)
        .max()
        .unwrap_or(0);
    let bitmap = usize::try_from(max_field.div_ceil(8)).map_err(|_| overflow())?;
    let overhead = schema
        .fields
        .len()
        .checked_mul(24)
        .and_then(|bytes| {
            bitmap
                .checked_mul(8)
                .and_then(|bitmap| bytes.checked_add(bitmap))
        })
        .and_then(|bytes| bytes.checked_add(256))
        .ok_or_else(overflow)?;
    schema
        .fields
        .iter()
        .filter(|field| !field.retired)
        .try_fold(overhead, |mut bytes, field| {
            let Some(value) = payload.get(&field.name) else {
                return Ok(bytes);
            };
            let value_bytes = match &field.data_type {
                DataType::Null
                | DataType::Boolean
                | DataType::Int
                | DataType::SmallInt
                | DataType::BigInt
                | DataType::ObjectId(_)
                | DataType::Float
                | DataType::Uuid => 16,
                DataType::Char { .. }
                | DataType::Varchar { .. }
                | DataType::Text
                | DataType::Name
                | DataType::Bytea => value.as_str().map_or(0, str::len),
                DataType::Date | DataType::Time | DataType::Timestamp => 64,
                DataType::Vector(_) => value
                    .as_array()
                    .map_or(0, Vec::len)
                    .checked_mul(size_of::<f32>())
                    .and_then(|bytes| bytes.checked_add(4))
                    .ok_or_else(overflow)?,
                // The stored text, which the encoder writes into a growing buffer.
                DataType::Json | DataType::Jsonb => serialized_json_bytes(value)?,
                // The decoded elements or fields, beside the text they take the
                // place of in the growing buffers.
                _ => {
                    bytes = add(bytes, retained_bytes(value)?)?;
                    serialized_json_bytes(value)?
                }
            };
            value_bytes
                .checked_mul(7)
                .and_then(|value| value.checked_add(128))
                .and_then(|value| bytes.checked_add(value))
                .ok_or_else(overflow)
        })
}

pub(super) struct PreparedVectorWrites {
    pub(super) fields: Vec<VectorFieldWrites>,
    pub(super) memory: Option<QueryMemoryReservation>,
}

pub(super) fn prepare_vector_writes(
    indexes: &[VectorIndexRecord],
    prepared: &[PreparedWrite<'_>],
    display_collection: Option<&str>,
) -> Result<PreparedVectorWrites, CassieError> {
    if indexes.is_empty() {
        return Ok(PreparedVectorWrites {
            fields: Vec::new(),
            memory: None,
        });
    }
    let request = NativePublicationControlScope::current_request_controls();
    let memory = request
        .as_ref()
        .map(|request| {
            let bytes = vector_write_bytes(indexes, prepared, display_collection)?;
            request.reserve_query_memory(bytes)
        })
        .transpose()?;
    let fields = Midge::vector_field_writes(
        indexes,
        &prepared
            .iter()
            .map(|write| (write.id, write.normalized_records.as_slice())),
        display_collection,
    );
    Ok(PreparedVectorWrites { fields, memory })
}

fn vector_write_bytes(
    indexes: &[VectorIndexRecord],
    prepared: &[PreparedWrite<'_>],
    display_collection: Option<&str>,
) -> Result<usize, CassieError> {
    use cassie_core::request::accounted::json::retained_btree_directory_bytes;

    // The sorted BTree entries and the output Vec overlap during handoff.
    // Missing vectors still retain their row ID and a full delta slot.
    let slot = size_of::<(String, Option<NormalizedVectorRecord>)>();
    let mut slot_bytes = if prepared.is_empty() {
        0
    } else {
        retained_btree_directory_bytes(prepared.len(), slot)?
    };
    // Charge the root promotion slot when a split can occur.
    if prepared.len() >= 11 {
        slot_bytes = add_size(slot_bytes, 11 * slot + 16 * size_of::<usize>())?;
    }
    slot_bytes = add_size(
        slot_bytes,
        prepared.len().checked_mul(slot).ok_or_else(overflow)?,
    )?;
    let row_ids = prepared
        .iter()
        .try_fold(0, |total, write| add_size(total, write.id.len()))?;
    let fields = indexes.iter().try_fold(0, |bytes, index| {
        add_size(
            bytes,
            add_size(size_of::<VectorFieldWrites>(), index.field.len())?,
        )
    })?;
    let base = add_size(slot_bytes, row_ids)?
        .checked_mul(indexes.len())
        .ok_or_else(overflow)?;
    let mut total = add_size(base, fields)?;
    for write in prepared {
        for record in &write.normalized_records {
            let coordinates = record
                .values
                .len()
                .checked_mul(size_of::<f32>())
                .ok_or_else(overflow)?;
            let names = [
                record.id.len(),
                record.field.len(),
                record.collection.len(),
                display_collection.map_or(0, str::len),
            ];
            let retained = names.into_iter().try_fold(coordinates, add_size)?;
            total = add_size(total, retained)?;
        }
    }
    Ok(total)
}

fn add_size(left: usize, right: usize) -> Result<usize, CassieError> {
    left.checked_add(right).ok_or_else(overflow)
}

#[cfg(test)]
mod tests {
    use super::{prepare_vector_writes, NativePublicationControlScope, PreparedWrite};
    use crate::adapter::StorageRequestContext;
    use crate::embeddings::{
        DistanceMetric, VectorIndexMetadata, VectorIndexRecord, VectorIndexType,
    };
    use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};

    #[test]
    fn should_keep_deleted_vector_delta_memory_until_the_vector_work_is_dropped() {
        // Arrange
        let index = VectorIndexRecord {
            collection: "items".to_owned(),
            field: "embedding".to_owned(),
            source_field: "embedding".to_owned(),
            metadata: VectorIndexMetadata {
                provider: "manual".to_owned(),
                model: "manual".to_owned(),
                dimensions: 3,
                metric: DistanceMetric::L2,
                index_type: VectorIndexType::IvfFlat,
                hnsw: None,
                hnsw_graph: None,
                ivfflat: None,
                ivfflat_training: None,
            },
        };
        let cancellation = RequestCancellation::new();
        let memory = RequestMemory::new(16 * 1024);
        let request =
            StorageRequestContext::new(None, Interruption::new(None, &cancellation), &memory);
        let scope = NativePublicationControlScope::enter(Some(&request));
        let id = "deleted-row".repeat(24);
        let prepared = vec![PreparedWrite {
            id: &id,
            payload: None,
            row_blob: None,
            normalized_records: Vec::new(),
        }];

        // Act
        let work =
            prepare_vector_writes(&[index], &prepared, None).expect("admitted vector deltas");
        drop(prepared);
        drop(scope);

        // Assert
        assert_eq!(work.fields[0].deltas.len(), 1);
        assert_eq!(work.fields[0].deltas[0].0, id);
        assert!(work.fields[0].deltas[0].1.is_none());
        assert!(memory.current_bytes() >= id.len());
        drop(work);
        assert_eq!(memory.current_bytes(), 0);
    }
}
