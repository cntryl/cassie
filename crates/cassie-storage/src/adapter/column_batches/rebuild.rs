use super::{
    column_index_segment_size, storage_v1, CassieError, ColumnBatchMetadata, IndexKind, IndexMeta,
    Midge, Query, CURRENT_COLUMN_BATCH_METADATA_FORMAT_VERSION,
    CURRENT_COLUMN_BATCH_SUMMARY_FORMAT_VERSION,
};
use crate::adapter::{NativePublicationControlScope, NativeStatementReadScope};
use crate::adapter::{OrderedRowScanRequest, RowDecode, StorageRequestContext};
use crate::column_batch_format_v1::encode_manifest;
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

impl Midge {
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
            .ok_or_else(|| CassieError::ResourceLimit("column segment directory overflow".into()))?;
        let _directory = controls.reserve_query_memory(directory_bytes)?;
        let mut metadata_memory = controls.reserve_query_memory(0)?;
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
        let mut documents = Vec::new();
        documents
            .try_reserve_exact(segment_capacity)
            .map_err(|error| {
                CassieError::ResourceLimit(format!(
                    "column segment directory allocation failed: {error}"
                ))
            })?;
        let mut segment_memories = Vec::with_capacity(segment_capacity);
        let mut segments = Vec::new();
        let mut source_row_count = 0usize;
        let mut segment_id = 0u64;

        while let Some(accounted) = cursor
            .next_accounted_document(self, controls)?
        {
            let (document, memory) = accounted.into_parts();
            documents.push(document);
            segment_memories.push(memory);
            source_row_count = source_row_count
                .checked_add(1)
                .ok_or_else(|| CassieError::ResourceLimit("column row count overflow".into()))?;
            if documents.len() == segment_capacity {
                let row_id_end = Some(documents[segment_size].id.clone());
                self.write_staged_column_segment(
                    &index,
                    &fields,
                    &row_schema,
                    segment_id,
                    &documents[..segment_size],
                    row_id_end,
                    &mut segments,
                    controls,
                )?;
                metadata_memory.try_grow(std::mem::size_of::<super::ColumnBatchSegmentMeta>())?;
                documents.drain(..segment_size);
                segment_memories.drain(..segment_size);
                segment_id = segment_id.checked_add(1).ok_or_else(|| {
                    CassieError::ResourceLimit("too many column segments".into())
                })?;
            }
        }
        if !documents.is_empty() {
            self.write_staged_column_segment(
                &index,
                &fields,
                &row_schema,
                segment_id,
                &documents,
                None,
                &mut segments,
                controls,
            )?;
            metadata_memory.try_grow(std::mem::size_of::<super::ColumnBatchSegmentMeta>())?;
            documents.clear();
            segment_memories.clear();
        }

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
            fields,
            segment_size,
            segments,
        };
        let manifest = encode_manifest(&metadata)?;
        metadata_memory.try_grow(manifest.len())?;
        let mut tx = self.begin_data_rw_tx_for(&index.collection)?;
        tx.put(
            Self::column_batch_metadata_key(relation_id, index_id),
            manifest,
            None,
        )
        .map_err(CassieError::from)?;
        controls.check_interruption()?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        self.record_column_batch_build(&[], true, 0, source_row_count);
        Ok(metadata)
    }

    fn write_staged_column_segment(
        &self,
        index: &IndexMeta,
        fields: &[String],
        row_schema: &crate::row_blob::RowSchema,
        segment_id: u64,
        documents: &[super::DocumentRef],
        row_id_end: Option<String>,
        segments: &mut Vec<super::ColumnBatchSegmentMeta>,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        controls.check_interruption()?;
        let mut workspace = controls.reserve_query_memory(0)?;
        let source_bytes = documents.iter().try_fold(0usize, |bytes, document| {
            cassie_runtime::memory::retained::add(
                bytes,
                cassie_runtime::accounted::json::retained_bytes(&document.payload)?
                    .saturating_add(document.id.len()),
            )
        })?;
        workspace.try_grow(source_bytes.saturating_mul(4).saturating_add(4096))?;
        let rows = storage_v1::rows_for_segment(documents, fields);
        let encoded = storage_v1::encode_segment(
            segment_id,
            1,
            rows.as_slice(),
            fields,
            row_schema,
            row_id_end,
        )?;
        let bytes = encoded
            .fields
            .values()
            .try_fold(encoded.row_ids.len(), |total, value| total.checked_add(value.len()))
            .ok_or_else(|| CassieError::ResourceLimit("column segment size overflow".into()))?;
        if bytes > source_bytes.saturating_mul(4).saturating_add(4096) {
            workspace.try_grow(
                bytes - source_bytes.saturating_mul(4).saturating_add(4096),
            )?;
        }
        let (relation_id, index_id) = Self::column_batch_storage_ids(index)?;
        let mut tx = self.begin_data_rw_tx_for(&index.collection)?;
        storage_v1::write_segment(&mut tx, relation_id, index_id, &encoded)?;
        controls.check_interruption()?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        segments.push(encoded.metadata.clone());
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn rebuild_column_batches_for_collection(
        &self,
        collection: &str,
    ) -> Result<usize, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let mut rebuilt = 0usize;
        for index in self.list_indexes()? {
            if index.collection == collection && index.kind == IndexKind::Column {
                self.rebuild_column_batches_for_index(&index)?;
                rebuilt += 1;
            }
        }
        Ok(rebuilt)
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
        let fields = index.normalized_fields();
        let segment_size = column_index_segment_size(&index)?;
        let mut documents = self.scan_documents(&index.collection)?;
        documents.sort_by(|left, right| left.id.cmp(&right.id));

        let row_schema = self.row_schema(&index.collection)?;
        let schema_version = row_schema.schema_version;
        let built_generation = self.collection_generation(&index.collection)?;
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
                    &row_schema,
                    row_id_end,
                )?
            } else {
                storage_v1::encode_segment(
                    segment_id,
                    1,
                    rows.as_slice(),
                    fields.as_slice(),
                    &row_schema,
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
        self.write_rebuilt_column_batches(&index, &metadata, &encoded_segments, target)?;
        self.record_column_batch_build(encoded_segments.as_slice(), true, 0, source_row_count);
        Ok(metadata)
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
