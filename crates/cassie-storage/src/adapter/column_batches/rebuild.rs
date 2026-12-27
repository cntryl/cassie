use super::{
    column_index_segment_size, storage_v1, CassieError, ColumnBatchMetadata, IndexKind, IndexMeta,
    Midge, Query, CURRENT_COLUMN_BATCH_METADATA_FORMAT_VERSION,
    CURRENT_COLUMN_BATCH_SUMMARY_FORMAT_VERSION,
};
use crate::adapter::{NativePublicationControlScope, NativeStatementReadScope};
use crate::adapter::{OrderedRowScanRequest, RowDecode, StorageRequestContext};
use crate::column_batch_format_v1::encode_manifest;
use cassie_core::types::Value;
use cntryl_lexkey::LexKey;

// Midge 0.9.0 caps detached validation at 8 MiB and charges 512 bytes for
// each operation in addition to its key and value. Leave room for other jobs.
const PREPARED_CHUNK_TX_BYTE_BUDGET: usize = 4 * 1024 * 1024;
const VALIDATION_OP_BYTES: usize = 512;

#[derive(Clone, Copy)]
enum RebuildTarget {
    Visible,
    Unpublished,
}

type ChunkRecord<'a> = (Vec<u8>, &'a [u8]);

fn column_batch_manifest_upper_bound(metadata_bytes: usize) -> Result<usize, CassieError> {
    cassie_core::request::accounted::retained::add(
        cassie_core::request::accounted::retained::mul(metadata_bytes, 4)?,
        4_096,
    )
    .map_err(Into::into)
}

pub(super) fn column_batch_metadata_retained_bytes(
    metadata: &ColumnBatchMetadata,
) -> Result<usize, CassieError> {
    use cassie_core::request::accounted::retained::{add, mul};
    use std::mem::size_of;

    let mut bytes = size_of::<ColumnBatchMetadata>();
    bytes = add(bytes, metadata.collection.capacity())?;
    bytes = add(bytes, metadata.index_name.capacity())?;
    bytes = add(bytes, mul(metadata.fields.capacity(), size_of::<String>())?)?;
    for field in &metadata.fields {
        bytes = add(bytes, field.capacity())?;
    }
    bytes = add(
        bytes,
        mul(
            metadata.segments.capacity(),
            size_of::<super::ColumnBatchSegmentMeta>(),
        )?,
    )?;
    for segment in &metadata.segments {
        bytes = add(bytes, column_batch_segment_retained_bytes(segment, false)?)?;
    }
    Ok(bytes)
}

fn column_batch_segment_retained_bytes(
    segment: &super::ColumnBatchSegmentMeta,
    include_inline: bool,
) -> Result<usize, CassieError> {
    use cassie_core::request::accounted::retained::{add, value_clone_bytes};
    use std::mem::size_of;

    let mut bytes = if include_inline {
        size_of::<super::ColumnBatchSegmentMeta>()
    } else {
        0
    };
    bytes = add(
        bytes,
        segment.row_id_start.as_ref().map_or(0, String::capacity),
    )?;
    bytes = add(
        bytes,
        segment.row_id_end.as_ref().map_or(0, String::capacity),
    )?;
    bytes = add(bytes, segment.row_ids.logical_type.capacity())?;
    bytes = add(bytes, segment.row_ids.codec_name.capacity())?;
    bytes = add(bytes, segment.row_ids.checksum_sha256.capacity())?;
    bytes = add(bytes, segment.summary_checksum.capacity())?;
    bytes = add(
        bytes,
        cassie_core::request::accounted::json::retained_btree_directory_bytes(
            segment.field_chunks.len(),
            size_of::<String>().saturating_add(size_of::<super::ColumnBatchChunkMeta>()),
        )?,
    )?;
    for (field, chunk) in &segment.field_chunks {
        bytes = add(bytes, field.capacity())?;
        bytes = add(bytes, chunk.logical_type.capacity())?;
        bytes = add(bytes, chunk.codec_name.capacity())?;
        bytes = add(bytes, chunk.checksum_sha256.capacity())?;
    }
    bytes = add(
        bytes,
        cassie_core::request::accounted::json::retained_btree_directory_bytes(
            segment.summaries.len(),
            size_of::<String>().saturating_add(size_of::<super::ColumnBatchFieldSummary>()),
        )?,
    )?;
    for (field, summary) in &segment.summaries {
        bytes = add(bytes, field.capacity())?;
        if let Some(value) = &summary.min {
            bytes = add(bytes, size_of::<Value>())?;
            bytes = add(bytes, value_clone_bytes(value)?)?;
        }
        if let Some(value) = &summary.max {
            bytes = add(bytes, size_of::<Value>())?;
            bytes = add(bytes, value_clone_bytes(value)?)?;
        }
    }
    Ok(bytes)
}

/// Encodes, persists and releases one segment of a rebuilt index at a time.
struct SegmentWriter<'a, 'c> {
    midge: &'a Midge,
    index: &'a IndexMeta,
    fields: &'a [String],
    row_schema: &'a crate::row_blob::RowSchema,
    controls: &'a StorageRequestContext<'c>,
    /// Holds what `segments` retains.
    memory: crate::adapter::QueryMemoryReservation,
    segments: Vec<super::ColumnBatchSegmentMeta>,
    next_id: u64,
}

impl SegmentWriter<'_, '_> {
    fn write(
        &mut self,
        documents: &[super::DocumentRef],
        row_id_end: Option<String>,
    ) -> Result<(), CassieError> {
        self.controls.check_interruption()?;
        let mut workspace = self.controls.reserve_query_memory(0)?;
        let source_bytes = documents.iter().try_fold(0usize, |bytes, document| {
            let payload_bytes =
                cassie_core::request::accounted::json::retained_bytes(&document.payload)?;
            cassie_core::request::accounted::retained::add(
                bytes,
                payload_bytes.saturating_add(document.id.len()),
            )
        })?;
        workspace.try_grow(source_bytes.saturating_mul(4).saturating_add(4096))?;
        let rows = storage_v1::rows_for_segment(documents, self.fields);
        let encoded = storage_v1::encode_segment(
            self.next_id,
            1,
            rows.as_slice(),
            self.fields,
            self.row_schema,
            row_id_end,
        )?;
        let bytes = encoded
            .fields
            .values()
            .try_fold(encoded.row_ids.len(), |total, value| {
                total.checked_add(value.len())
            })
            .ok_or_else(|| CassieError::ResourceLimit("column segment size overflow".into()))?;
        if bytes > source_bytes.saturating_mul(4).saturating_add(4096) {
            workspace.try_grow(bytes - source_bytes.saturating_mul(4).saturating_add(4096))?;
        }
        let (relation_id, index_id) = Midge::column_batch_storage_ids(self.index)?;
        let mut tx = self.midge.begin_data_rw_tx_for(&self.index.collection)?;
        storage_v1::write_segment(&mut tx, relation_id, index_id, &encoded)?;
        self.controls.check_interruption()?;
        tx.commit(self.midge.write_options_buffered())
            .map_err(CassieError::from)?;
        let segment = encoded.metadata.clone();
        let old_capacity = self.segments.capacity();
        let retained = column_batch_segment_retained_bytes(&segment, false)?;
        self.memory.try_grow(retained)?;
        if self.segments.len() == old_capacity {
            let next_capacity = old_capacity.saturating_mul(2).max(4);
            self.memory.try_grow(
                next_capacity
                    .checked_sub(old_capacity)
                    .and_then(|growth| {
                        growth.checked_mul(std::mem::size_of::<super::ColumnBatchSegmentMeta>())
                    })
                    .ok_or_else(|| {
                        CassieError::ResourceLimit("column metadata capacity overflow".into())
                    })?,
            )?;
        }
        self.segments.push(segment);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| CassieError::ResourceLimit("too many column segments".into()))?;
        Ok(())
    }
}

/// An empty list with room for the documents of one segment.
fn segment_directory(capacity: usize) -> Result<Vec<super::DocumentRef>, CassieError> {
    let mut documents = Vec::new();
    documents.try_reserve_exact(capacity).map_err(|error| {
        CassieError::ResourceLimit(format!(
            "column segment directory allocation failed: {error}"
        ))
    })?;
    Ok(documents)
}

impl Midge {
    fn publish_rebuilt_metadata(
        &self,
        metadata: &ColumnBatchMetadata,
        mut metadata_memory: crate::adapter::QueryMemoryReservation,
        (relation_id, index_id): (u64, u64),
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        let metadata_bytes = column_batch_metadata_retained_bytes(metadata)?;
        if metadata_bytes > metadata_memory.bytes() {
            metadata_memory.try_grow(metadata_bytes - metadata_memory.bytes())?;
        }
        let manifest_bytes = column_batch_manifest_upper_bound(metadata_bytes)?;
        metadata_memory.try_grow(manifest_bytes)?;
        let manifest = encode_manifest(metadata)?;
        metadata_memory.shrink_to(
            metadata_bytes
                .saturating_add(manifest.len())
                .min(metadata_memory.bytes()),
        );
        let mut tx = self.begin_data_rw_tx_for(&metadata.collection)?;
        tx.put(
            Self::column_batch_metadata_key(relation_id, index_id),
            manifest,
            None,
        )
        .map_err(CassieError::from)?;
        controls.check_interruption()?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(())
    }

    /// Rebuilds one restored column index without retaining the source
    /// relation. Each controlled segment is encoded, persisted, and released
    /// before the next source row is read.
    pub(in crate::adapter) fn rebuild_staged_column_batch_index(
        &self,
        index: &IndexMeta,
        controls: &StorageRequestContext<'_>,
    ) -> Result<ColumnBatchMetadata, CassieError> {
        if index.kind != IndexKind::Column {
            return Err(CassieError::Unsupported(
                "column batch rebuild requires a column index".to_string(),
            ));
        }
        controls.check_interruption()?;
        let mut index = index.clone();
        index.collection = self.canonical_collection_name(&index.collection);
        let fields = index.normalized_fields();
        let segment_size = column_index_segment_size(&index)?;
        let row_schema = self.row_schema(&index.collection)?;
        let schema_version = row_schema.schema_version;
        let built_generation = self.collection_generation(&index.collection)?;
        let (relation_id, index_id) = Self::column_batch_storage_ids(&index)?;
        self.clear_unpublished_column_chunks(
            &index.collection,
            Self::column_batch_index_prefix(relation_id, index_id),
        )?;

        let segment_capacity = segment_size
            .checked_add(1)
            .ok_or_else(|| CassieError::ResourceLimit("column segment size overflow".into()))?;
        let directory_bytes = segment_capacity
            .checked_mul(
                std::mem::size_of::<super::DocumentRef>()
                    .saturating_add(std::mem::size_of::<crate::adapter::QueryMemoryReservation>()),
            )
            .ok_or_else(|| {
                CassieError::ResourceLimit("column segment directory overflow".into())
            })?;
        let _directory = controls.reserve_query_memory(directory_bytes)?;
        let mut writer = SegmentWriter {
            midge: self,
            index: &index,
            fields: &fields,
            row_schema: &row_schema,
            controls,
            memory: controls.reserve_query_memory(0)?,
            segments: Vec::new(),
            next_id: 0,
        };
        let mut cursor = self.open_controlled_ordered_row_cursor(
            OrderedRowScanRequest {
                collection: &index.collection,
                decode: RowDecode::Full,
                start_bound: None,
                end_bound: None,
                reverse: false,
                limit: None,
            },
            controls,
        )?;
        let mut documents = segment_directory(segment_capacity)?;
        let mut segment_memories = Vec::with_capacity(segment_capacity);
        let mut source_row_count = 0usize;

        while let Some(accounted) = cursor.next_accounted_document(self, controls)? {
            let (document, memory) = accounted.into_parts();
            documents.push(document);
            segment_memories.push(memory);
            source_row_count = source_row_count
                .checked_add(1)
                .ok_or_else(|| CassieError::ResourceLimit("column row count overflow".into()))?;
            if documents.len() == segment_capacity {
                let row_id_end = Some(documents[segment_size].id.clone());
                writer.write(&documents[..segment_size], row_id_end)?;
                documents.drain(..segment_size);
                segment_memories.drain(..segment_size);
            }
        }
        if !documents.is_empty() {
            writer.write(&documents, None)?;
            documents.clear();
            segment_memories.clear();
        }

        let SegmentWriter {
            memory, segments, ..
        } = writer;
        let metadata = ColumnBatchMetadata {
            metadata_format_version: CURRENT_COLUMN_BATCH_METADATA_FORMAT_VERSION,
            summary_format_version: CURRENT_COLUMN_BATCH_SUMMARY_FORMAT_VERSION,
            manifest_revision: 1,
            next_segment_id: u64::try_from(segments.len())
                .map_err(|_| CassieError::ResourceLimit("too many column segments".into()))?,
            collection: index.collection.clone(),
            index_name: index.name.clone(),
            schema_version,
            built_generation,
            source_row_count,
            fields: fields.clone(),
            segment_size,
            segments,
        };
        self.publish_rebuilt_metadata(&metadata, memory, (relation_id, index_id), controls)?;
        self.record_column_batch_build(&[], true, 0, source_row_count);
        Ok(metadata)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn rebuild_column_batches_for_collection(
        &self,
        collection: &str,
    ) -> Result<usize, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let indexes = self.visible_column_indexes(&collection)?;
        for index in &indexes {
            self.rebuild_column_batches_for_index(index)?;
        }
        Ok(indexes.len())
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn rebuild_column_batches_for_index(
        &self,
        index: &IndexMeta,
    ) -> Result<ColumnBatchMetadata, CassieError> {
        self.rebuild_column_batches_for_index_with_policy(index, false, RebuildTarget::Visible)
    }

    #[doc(hidden)]
    pub fn rebuild_column_batches_plain_for_benchmark(
        &self,
        collection: &str,
        index_name: &str,
    ) -> Result<ColumnBatchMetadata, CassieError> {
        let index = self
            .get_index(collection, index_name)?
            .ok_or_else(|| CassieError::Execution(format!("index not found: {index_name}")))?;
        self.rebuild_column_batches_for_index_with_policy(&index, true, RebuildTarget::Visible)
    }

    pub(in crate::adapter) fn rebuild_prepared_column_batches_for_index(
        &self,
        index: &IndexMeta,
    ) -> Result<(), CassieError> {
        if self.has_staged_transactional_ddl_scope() {
            return self.rebuild_column_batches_for_index(index).map(|_| ());
        }
        let _fresh_reads = NativeStatementReadScope::enter(None, None);
        if self.get_index(&index.collection, &index.name)?.is_some() {
            return self.rebuild_column_batches_for_index(index).map(|_| ());
        }

        self.rebuild_column_batches_for_index_with_policy(index, false, RebuildTarget::Unpublished)
            .map(|_| ())
    }

    fn rebuild_column_batches_for_index_with_policy(
        &self,
        index: &IndexMeta,
        force_plain: bool,
        target: RebuildTarget,
    ) -> Result<ColumnBatchMetadata, CassieError> {
        if index.kind != IndexKind::Column {
            return Err(CassieError::Unsupported(
                "column batch rebuild requires a column index".to_string(),
            ));
        }

        let mut index = index.clone();
        index.collection = self.canonical_collection_name(&index.collection);
        let mut documents = self.scan_documents(&index.collection)?;
        documents.sort_by(|left, right| left.id.cmp(&right.id));
        let row_schema = self.row_schema(&index.collection)?;
        let built_generation = self.collection_generation(&index.collection)?;
        let (metadata, encoded_segments) = Self::encode_rebuilt_column_batches(
            &index,
            &documents,
            &row_schema,
            built_generation,
            force_plain,
        )?;
        self.write_rebuilt_column_batches(&index, &metadata, &encoded_segments, target)?;
        self.record_column_batch_build(&encoded_segments, true, 0, metadata.source_row_count);
        Ok(metadata)
    }

    pub(super) fn stage_rebuilt_column_index(
        tx: &mut crate::adapter::AdapterTransaction,
        index: &IndexMeta,
        documents: &[super::DocumentRef],
        row_schema: &crate::row_blob::RowSchema,
        built_generation: u64,
    ) -> Result<Vec<storage_v1::EncodedSegment>, CassieError> {
        let (metadata, encoded) = Self::encode_rebuilt_column_batches(
            index,
            documents,
            row_schema,
            built_generation,
            false,
        )?;
        let (relation_id, index_id) = Self::column_batch_storage_ids(index)?;
        let key = Self::column_batch_metadata_key(relation_id, index_id);
        let old_manifest = tx.get(&key).map_err(CassieError::from)?;
        if tx.publishes_natively() {
            tx.assert_value(key.clone(), old_manifest.map(|raw| raw.to_vec()))
                .map_err(CassieError::from)?;
        }
        Self::delete_keys_with_prefix(tx, Self::column_batch_index_prefix(relation_id, index_id))?;
        for segment in &encoded {
            storage_v1::write_segment(tx, relation_id, index_id, segment)?;
        }
        tx.put(key, encode_manifest(&metadata)?, None)
            .map_err(CassieError::from)?;
        Ok(encoded)
    }

    fn encode_rebuilt_column_batches(
        index: &IndexMeta,
        documents: &[super::DocumentRef],
        row_schema: &crate::row_blob::RowSchema,
        built_generation: u64,
        force_plain: bool,
    ) -> Result<(ColumnBatchMetadata, Vec<storage_v1::EncodedSegment>), CassieError> {
        let fields = index.normalized_fields();
        let segment_size = column_index_segment_size(index)?;
        let schema_version = row_schema.schema_version;
        let source_row_count = documents.len();
        let mut encoded_segments = Vec::new();
        for (position, chunk) in documents.chunks(segment_size).enumerate() {
            let segment_id = u64::try_from(position)
                .map_err(|_| CassieError::ResourceLimit("too many column segments".to_string()))?;
            let rows = storage_v1::rows_for_segment(chunk, fields.as_slice());
            let next_position = position
                .checked_add(1)
                .and_then(|position| position.checked_mul(segment_size))
                .ok_or_else(|| {
                    CassieError::ResourceLimit("column segment range overflow".to_string())
                })?;
            let row_id_end = documents
                .get(next_position)
                .map(|document| document.id.clone());
            let encoded = if force_plain {
                storage_v1::encode_plain_segment_for_benchmark(
                    segment_id,
                    1,
                    rows.as_slice(),
                    fields.as_slice(),
                    row_schema,
                    row_id_end,
                )?
            } else {
                storage_v1::encode_segment(
                    segment_id,
                    1,
                    rows.as_slice(),
                    fields.as_slice(),
                    row_schema,
                    row_id_end,
                )?
            };
            encoded_segments.push(encoded);
        }

        let segments = encoded_segments
            .iter()
            .map(|segment| segment.metadata.clone())
            .collect::<Vec<_>>();
        let next_segment_id = u64::try_from(segments.len())
            .map_err(|_| CassieError::ResourceLimit("too many column segments".to_string()))?;
        let metadata = ColumnBatchMetadata {
            metadata_format_version: CURRENT_COLUMN_BATCH_METADATA_FORMAT_VERSION,
            summary_format_version: CURRENT_COLUMN_BATCH_SUMMARY_FORMAT_VERSION,
            manifest_revision: 1,
            next_segment_id,
            collection: index.collection.clone(),
            index_name: index.name.clone(),
            schema_version,
            built_generation,
            source_row_count,
            fields,
            segment_size,
            segments,
        };
        Ok((metadata, encoded_segments))
    }

    fn write_rebuilt_column_batches(
        &self,
        index: &IndexMeta,
        metadata: &ColumnBatchMetadata,
        encoded_segments: &[storage_v1::EncodedSegment],
        target: RebuildTarget,
    ) -> Result<(), CassieError> {
        let (relation_id, index_id) = Self::column_batch_storage_ids(index)?;

        let manifest = encode_manifest(metadata)?;
        let mut data_tx = match target {
            RebuildTarget::Visible => {
                let mut tx = self.begin_data_rw_tx_for(&index.collection)?;
                Self::delete_keys_with_prefix(
                    &mut tx,
                    Self::column_batch_index_prefix(relation_id, index_id),
                )?;
                for segment in encoded_segments {
                    storage_v1::write_segment(&mut tx, relation_id, index_id, segment)?;
                }
                tx
            }
            RebuildTarget::Unpublished => {
                self.stage_unpublished_column_chunks(
                    &index.collection,
                    relation_id,
                    index_id,
                    encoded_segments,
                )?;
                self.begin_data_rw_tx_for(&index.collection)?
            }
        };
        data_tx
            .put(
                Self::column_batch_metadata_key(relation_id, index_id),
                manifest,
                None,
            )
            .map_err(CassieError::from)?;
        data_tx
            .commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    fn stage_unpublished_column_chunks(
        &self,
        collection: &str,
        relation_id: u64,
        index_id: u64,
        segments: &[storage_v1::EncodedSegment],
    ) -> Result<(), CassieError> {
        // A prepared publication can have committed only part of this identity.
        // Clear those artifacts before retrying, then let the caller write the
        // manifest last. The catalog index remains absent throughout.
        let controls = NativePublicationControlScope::current_request_controls();
        if let Some(controls) = controls.as_ref() {
            controls.check_interruption()?;
        }
        self.clear_unpublished_column_chunks(
            collection,
            Self::column_batch_index_prefix(relation_id, index_id),
        )?;
        let records = segments
            .iter()
            .flat_map(|segment| storage_v1::segment_records(relation_id, index_id, segment));
        for batch in prepared_record_batches(records, PREPARED_CHUNK_TX_BYTE_BUDGET) {
            if let Some(controls) = controls.as_ref() {
                controls.check_interruption()?;
            }
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            for (key, bytes) in batch {
                tx.put(key, bytes.to_vec(), None)
                    .map_err(CassieError::from)?;
            }
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)?;
        }
        Ok(())
    }

    fn clear_unpublished_column_chunks(
        &self,
        collection: &str,
        prefix: Vec<u8>,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        if tx
            .scan(&Query::new().prefix(prefix.clone().into()).limit(1))
            .map_err(CassieError::from)?
            .next()
            .transpose()
            .map_err(CassieError::from)?
            .is_none()
        {
            return Ok(());
        }

        // A single half-open delete covers earlier chunks and an earlier
        // manifest without a validation reservation proportional to their count.
        let end = LexKey::prefix_end(&prefix);
        tx.delete_range(prefix, end).map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }
}

pub(super) fn prepared_record_batches<'a>(
    records: impl Iterator<Item = ChunkRecord<'a>>,
    byte_budget: usize,
) -> impl Iterator<Item = Vec<ChunkRecord<'a>>> {
    let mut records = records.peekable();
    std::iter::from_fn(move || {
        let mut batch = Vec::new();
        let mut bytes = 0usize;
        while let Some((key, value)) = records.peek() {
            let next_bytes = bytes
                .saturating_add(VALIDATION_OP_BYTES)
                .saturating_add(key.len())
                .saturating_add(value.len());
            // An individual record must remain intact. Midge admits it or
            // reports the applicable native limit for its own transaction.
            if !batch.is_empty() && next_bytes > byte_budget {
                break;
            }
            batch.extend(records.next());
            bytes = next_bytes;
        }
        (!batch.is_empty()).then_some(batch)
    })
}
