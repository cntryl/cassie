use std::collections::{BTreeSet, HashSet};

use crate::adapter::ColumnBatchSummaryDecision;
use crate::adapter::{QueryMemoryReservation, StorageRequestContext};
use crate::catalog::{ColumnBatchMetadata, ColumnBatchRow, IndexKind, IndexMeta};

use super::{
    collect_scan, column_batch_summaries, column_index_segment_size, column_values,
    load_column_batch_segment, summary_checksum, CassieError, ColumnBatchScanFallbackReason, Midge,
    Query, CURRENT_COLUMN_BATCH_CODEC_VERSION, CURRENT_COLUMN_BATCH_METADATA_FORMAT_VERSION,
    CURRENT_COLUMN_BATCH_SUMMARY_FORMAT_VERSION,
};
use crate::column_batch_format_v1::decode_manifest;
use crate::row_blob::RowSchema;

mod startup;
pub(in crate::adapter) use startup::StartupValidationMetrics;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ValidationDepth {
    Metadata,
    Summaries,
    ColumnStore,
}

struct SegmentValidationOptions<'a> {
    depth: ValidationDepth,
    current_generation: u64,
    controls: Option<&'a StorageRequestContext<'a>>,
}

pub struct ControlledColumnBatchMetadata {
    pub metadata: Box<ColumnBatchMetadata>,
    pub memory: QueryMemoryReservation,
}

pub enum ControlledColumnBatchSummaryDecision {
    Ready(ControlledColumnBatchMetadata),
    Fallback(crate::adapter::ColumnBatchScanFallbackReason),
}

type ValidationResult<T> = Result<T, ColumnBatchScanFallbackReason>;

impl Midge {
    /// Validates the latest column-batch format and every persisted segment before summaries are
    /// used to answer a query.
    ///
    /// # Errors
    ///
    /// Returns an error when the durable storage state cannot be read.
    pub fn prepare_column_batch_summaries(
        &self,
        collection: &str,
        index: &IndexMeta,
        requested_fields: &[String],
    ) -> Result<ColumnBatchSummaryDecision, CassieError> {
        self.validate_column_batch_index(
            collection,
            index,
            requested_fields,
            ValidationDepth::Summaries,
        )
    }

    ///
    /// # Errors
    /// Returns an error when the request is interrupted or a summary cannot be read or decoded.
    pub fn prepare_column_batch_summaries_controlled(
        &self,
        collection: &str,
        index: &IndexMeta,
        requested_fields: &[String],
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledColumnBatchSummaryDecision, CassieError> {
        self.validate_column_batch_index_controlled(
            collection,
            index,
            requested_fields,
            ValidationDepth::Summaries,
            controls,
        )
    }

    pub(super) fn prepare_column_batch_scan_metadata(
        &self,
        collection: &str,
        index: &IndexMeta,
        requested_fields: &[String],
    ) -> Result<ColumnBatchSummaryDecision, CassieError> {
        self.validate_column_batch_index(
            collection,
            index,
            requested_fields,
            ValidationDepth::Metadata,
        )
    }

    pub(super) fn prepare_column_batch_scan_metadata_controlled(
        &self,
        collection: &str,
        index: &IndexMeta,
        requested_fields: &[String],
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledColumnBatchSummaryDecision, CassieError> {
        self.validate_column_batch_index_controlled(
            collection,
            index,
            requested_fields,
            ValidationDepth::Metadata,
            controls,
        )
    }

    /// Why no query reads the column batches of `index`, as far as the
    /// maintenance debt of its table and the header of its manifest show it. A
    /// damaged segment is only found when it is read.
    ///
    /// # Errors
    ///
    /// Returns an error when the durable storage state cannot be read.
    pub fn unused_column_index_reason(
        &self,
        index: &IndexMeta,
    ) -> Result<Option<ColumnBatchScanFallbackReason>, CassieError> {
        let collection = self.canonical_collection_name(&index.collection);
        if self.has_column_batch_maintenance_debt(&collection)? {
            return Ok(Some(ColumnBatchScanFallbackReason::MaintenancePending));
        }
        let Some(index) = self.get_index(&collection, &index.name)? else {
            return Ok(Some(ColumnBatchScanFallbackReason::NoCoveringIndex));
        };
        let (relation_id, index_id) = Self::column_batch_storage_ids(&index)?;
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let key = Self::column_batch_metadata_key(relation_id, index_id);
        let Some(raw) = tx.get(&key).map_err(CassieError::from)? else {
            return Ok(Some(ColumnBatchScanFallbackReason::MissingMetadata));
        };
        if let Err(reason) = check_manifest_versions(&raw) {
            return Ok(Some(reason));
        }
        let Ok(built) = crate::column_batch_format_v1::built_generation(&raw) else {
            return Ok(Some(ColumnBatchScanFallbackReason::InvalidMetadata));
        };
        let current = Self::load_collection_generation_from_tx(&tx, &collection)?;
        Ok((built != current).then_some(ColumnBatchScanFallbackReason::GenerationMismatch))
    }

    /// Rebuilds the column batches that are behind their rows or in an older
    /// format. An index that cannot be checked or rebuilt is left unused and
    /// recorded as maintenance debt.
    ///
    /// # Errors
    /// Returns an error if the index definitions or the debt cannot be read or written.
    pub fn reconcile_column_batch_indexes(&self) -> Result<(), CassieError> {
        use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};

        let cancellation = RequestCancellation::new();
        let memory = RequestMemory::new(cassie_core::request::DEFAULT_QUERY_MEMORY_BUDGET_BYTES);
        let controls =
            StorageRequestContext::new(None, Interruption::new(None, &cancellation), &memory);
        self.reconcile_column_batch_indexes_at_startup(&controls)
    }

    /// Audit derived heap indexes against their authoritative rows using the
    /// startup memory allowance. Record an unavailable index as maintenance debt.
    ///
    /// # Errors
    /// Returns an error if interrupted or if definitions or debt cannot be read or written.
    pub fn reconcile_column_batch_indexes_at_startup(
        &self,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        let indexes = self
            .list_indexes()?
            .into_iter()
            .filter(|index| index.kind == IndexKind::Column)
            .collect::<Vec<_>>();
        for index in indexes {
            controls.check_interruption()?;
            let collection = self.canonical_collection_name(&index.collection);
            let write_gate = self.collection_write_gate(&collection);
            let _write_guard = write_gate.lock();
            // The index is derived from the rows, so the server starts without it.
            if let Err(error) = self.reconcile_column_batch_index(&collection, &index, controls) {
                controls.check_interruption()?;
                tracing::warn!(
                    table = %collection,
                    index = %index.name,
                    %error,
                    "the column index is left unused: drop and create it again"
                );
                let generation = self.collection_generation(&collection)?;
                self.record_column_batch_failure(&collection, generation, &error)?;
            }
        }
        Ok(())
    }

    /// Reconciles column indexes while a restored database is still staged.
    ///
    /// # Errors
    /// Returns an error if restored column definitions or artifacts cannot be
    /// read or reconciled.
    pub fn reconcile_staged_column_batch_indexes(
        &self,
        staged: &crate::adapter::StagedDatabaseFamily,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        crate::adapter::databases::staged_scope::with_staged_database(staged, || {
            controls.check_interruption()?;
            let indexes = self
                .list_indexes()?
                .into_iter()
                .filter(|index| index.kind == IndexKind::Column)
                .collect::<Vec<_>>();
            for index in indexes {
                controls.check_interruption()?;
                let collection = self.canonical_collection_name(&index.collection);
                if let Err(error) = self.rebuild_staged_column_batch_index(&index, controls) {
                    let generation = self.collection_generation(&collection)?;
                    self.record_column_batch_failure(&collection, generation, &error)?;
                }
            }
            Ok(())
        })
    }

    fn reconcile_column_batch_index(
        &self,
        collection: &str,
        index: &IndexMeta,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        let fields = index
            .normalized_fields()
            .iter()
            .map(|field| {
                cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(field)
            })
            .collect::<Vec<_>>();
        let mut checked = self.validate_startup_index(collection, index, &fields, controls)?;
        if let startup::StartupCheck::Debt(generation) = checked {
            self.complete_column_batch_maintenance(collection, generation, None)?;
            checked = self.validate_startup_index(collection, index, &fields, controls)?;
        }
        if matches!(checked, startup::StartupCheck::Rebuild(_)) {
            self.rebuild_column_batches_for_index(index)?;
            checked = self.validate_startup_index(collection, index, &fields, controls)?;
        }
        match checked {
            startup::StartupCheck::Ready => Ok(()),
            startup::StartupCheck::Debt(_) => Err(CassieError::Parse(
                "column batch maintenance remains pending".to_owned(),
            )),
            startup::StartupCheck::Rebuild(reason) => Err(CassieError::Parse(format!(
                "column batch reconciliation failed: {}",
                reason.as_str()
            ))),
        }
    }

    fn validate_column_batch_index(
        &self,
        collection: &str,
        index: &IndexMeta,
        requested_fields: &[String],
        depth: ValidationDepth,
    ) -> Result<ColumnBatchSummaryDecision, CassieError> {
        let collection = self.canonical_collection_name(collection);
        if self.has_column_batch_maintenance_debt(&collection)? {
            return Ok(fallback(ColumnBatchScanFallbackReason::MaintenancePending));
        }
        let Some(index) = self.get_index(&collection, &index.name)? else {
            return Ok(fallback(ColumnBatchScanFallbackReason::NoCoveringIndex));
        };
        if index.kind != IndexKind::Column {
            return Ok(fallback(ColumnBatchScanFallbackReason::NoCoveringIndex));
        }
        let (relation_id, index_id) = Self::column_batch_storage_ids(&index)?;
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let metadata_key = Self::column_batch_metadata_key(relation_id, index_id);
        let Some(raw) = tx.get(&metadata_key).map_err(CassieError::from)? else {
            return Ok(fallback(ColumnBatchScanFallbackReason::MissingMetadata));
        };
        let metadata = match decode_latest_column_batch_metadata(&raw) {
            Ok(metadata) => metadata,
            Err(reason) => return Ok(fallback(reason)),
        };
        let current_generation = match self.validate_column_batch_contract(
            &collection,
            &index,
            requested_fields,
            &metadata,
            None,
        )? {
            Ok(generation) => generation,
            Err(reason) => return Ok(fallback(reason)),
        };
        if let Err(reason) =
            Self::validate_column_batch_keys(&tx, &metadata, relation_id, index_id)?
        {
            return Ok(fallback(reason));
        }
        let persisted_rows = match self.validate_column_batch_segments(
            &tx,
            &collection,
            &index,
            &metadata,
            &SegmentValidationOptions {
                depth,
                current_generation,
                controls: None,
            },
        )? {
            Ok(rows) => rows,
            Err(reason) => return Ok(fallback(reason)),
        };
        if depth == ValidationDepth::ColumnStore
            && !self.column_batch_source_matches(&collection, &metadata, &persisted_rows)?
        {
            return Ok(fallback(
                ColumnBatchScanFallbackReason::SourceRowCountMismatch,
            ));
        }
        if self.collection_generation(&collection)? != current_generation {
            return Ok(fallback(ColumnBatchScanFallbackReason::GenerationMismatch));
        }
        Ok(ColumnBatchSummaryDecision::Ready(Box::new(metadata)))
    }

    fn validate_column_batch_index_controlled(
        &self,
        collection: &str,
        index: &IndexMeta,
        requested_fields: &[String],
        depth: ValidationDepth,
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledColumnBatchSummaryDecision, CassieError> {
        check_controls(controls)?;
        let collection = self.canonical_collection_name(collection);
        if self.has_column_batch_maintenance_debt(&collection)? {
            return Ok(controlled_fallback(
                ColumnBatchScanFallbackReason::MaintenancePending,
            ));
        }
        let Some(index) = self.get_index(&collection, &index.name)? else {
            return Ok(controlled_fallback(
                ColumnBatchScanFallbackReason::NoCoveringIndex,
            ));
        };
        if index.kind != IndexKind::Column {
            return Ok(controlled_fallback(
                ColumnBatchScanFallbackReason::NoCoveringIndex,
            ));
        }
        let (relation_id, index_id) = Self::column_batch_storage_ids(&index)?;
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let metadata_key = Self::column_batch_metadata_key(relation_id, index_id);
        let Some(raw) = tx.get(&metadata_key).map_err(CassieError::from)? else {
            return Ok(controlled_fallback(
                ColumnBatchScanFallbackReason::MissingMetadata,
            ));
        };
        check_controls(controls)?;
        let retained_bytes = controlled_metadata_retained_bytes(&metadata_key, &raw)?;
        let memory = controls.reserve_query_memory(retained_bytes)?;
        let metadata = match decode_latest_column_batch_metadata(&raw) {
            Ok(metadata) => metadata,
            Err(reason) => return Ok(controlled_fallback(reason)),
        };
        let current_generation = match self.validate_column_batch_contract(
            &collection,
            &index,
            requested_fields,
            &metadata,
            None,
        )? {
            Ok(generation) => generation,
            Err(reason) => return Ok(controlled_fallback(reason)),
        };
        let persisted_rows = match self.validate_column_batch_segments(
            &tx,
            &collection,
            &index,
            &metadata,
            &SegmentValidationOptions {
                depth,
                current_generation,
                controls: Some(controls),
            },
        )? {
            Ok(rows) => rows,
            Err(reason) => return Ok(controlled_fallback(reason)),
        };
        debug_assert_eq!(persisted_rows, [] as [ColumnBatchRow; 0]);
        if self.collection_generation(&collection)? != current_generation {
            return Ok(controlled_fallback(
                ColumnBatchScanFallbackReason::GenerationMismatch,
            ));
        }
        Ok(ControlledColumnBatchSummaryDecision::Ready(
            ControlledColumnBatchMetadata {
                metadata: Box::new(metadata),
                memory,
            },
        ))
    }

    fn validate_column_batch_contract(
        &self,
        collection: &str,
        index: &IndexMeta,
        requested_fields: &[String],
        metadata: &ColumnBatchMetadata,
        snapshot: Option<(u64, u32)>,
    ) -> Result<ValidationResult<u64>, CassieError> {
        if metadata.collection != collection || metadata.index_name != index.name {
            return Ok(Err(ColumnBatchScanFallbackReason::InvalidMetadata));
        }
        let current_generation = match snapshot {
            Some((generation, _)) => generation,
            None => self.collection_generation(collection)?,
        };
        if metadata.built_generation != current_generation {
            return Ok(Err(ColumnBatchScanFallbackReason::GenerationMismatch));
        }
        let schema_version = match snapshot {
            Some((_, version)) => version,
            None => self.row_schema(collection)?.schema_version,
        };
        if metadata.schema_version != schema_version {
            return Ok(Err(ColumnBatchScanFallbackReason::SchemaVersionMismatch));
        }
        let index_fields = stored_fields(index.normalized_fields().as_slice());
        let metadata_fields = stored_fields(metadata.fields.as_slice());
        if metadata_fields != index_fields {
            return Ok(Err(ColumnBatchScanFallbackReason::FieldCoverageMismatch));
        }
        if metadata.segment_size != column_index_segment_size(index)? {
            return Ok(Err(ColumnBatchScanFallbackReason::SegmentSizeMismatch));
        }
        let requested = requested_fields
            .iter()
            .filter_map(|field| {
                metadata
                    .fields
                    .iter()
                    .find(|stored| {
                        cassie_sql::column_identifier::ColumnIdentifierPath::matches_stored_field(
                            field, stored,
                        )
                    })
                    .map(|stored| {
                        cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(
                            stored,
                        )
                    })
            })
            .collect::<BTreeSet<_>>();
        if requested_fields.iter().any(|field| {
            !metadata.fields.iter().any(|stored| {
                cassie_sql::column_identifier::ColumnIdentifierPath::matches_stored_field(
                    field, stored,
                )
            })
        }) || !requested.is_subset(&metadata_fields)
        {
            return Ok(Err(ColumnBatchScanFallbackReason::FieldCoverageMismatch));
        }
        if let Some(reason) = invalid_segment_manifest_reason(metadata) {
            return Ok(Err(reason));
        }
        Ok(Ok(current_generation))
    }

    fn validate_column_batch_keys(
        tx: &crate::adapter::AdapterTransaction,
        metadata: &ColumnBatchMetadata,
        relation_id: u64,
        index_id: u64,
    ) -> Result<ValidationResult<()>, CassieError> {
        let prefix = Self::column_batch_index_prefix(relation_id, index_id);
        let entries = collect_scan(
            tx.scan(&Query::new().prefix(prefix.into()))
                .map_err(CassieError::from)?,
        )?;
        let expected_keys = expected_column_batch_keys(metadata, relation_id, index_id);
        let actual_keys = entries
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<HashSet<_>>();
        if expected_keys.iter().any(|key| !actual_keys.contains(key)) {
            return Ok(Err(ColumnBatchScanFallbackReason::SegmentMissing));
        }
        Ok(Ok(()))
    }

    fn validate_column_batch_segments(
        &self,
        tx: &crate::adapter::AdapterTransaction,
        collection: &str,
        index: &IndexMeta,
        metadata: &ColumnBatchMetadata,
        options: &SegmentValidationOptions<'_>,
    ) -> Result<ValidationResult<Vec<ColumnBatchRow>>, CassieError> {
        let row_schema = self.row_schema(collection)?;
        let capacity = if options.depth == ValidationDepth::ColumnStore {
            metadata.source_row_count
        } else {
            0
        };
        let mut persisted_rows = Vec::with_capacity(capacity);
        for segment in &metadata.segments {
            if let Err(reason) = validate_segment_header(metadata, segment)? {
                return Ok(Err(reason));
            }
            if options.depth == ValidationDepth::Metadata {
                continue;
            }
            let _segment_memory = if let Some(controls) = options.controls {
                super::check_column_batch_controls(self, controls)?;
                Some(controls.reserve_query_memory(controlled_segment_retained_bytes(segment)?)?)
            } else {
                None
            };
            let loaded = match load_column_batch_segment(tx, index, segment)? {
                Ok(loaded) => loaded,
                Err(reason) => return Ok(Err(reason)),
            };
            if let Err(reason) =
                validate_segment_contents(metadata, segment, &row_schema, &loaded.rows)
            {
                return Ok(Err(reason));
            }
            if options.depth == ValidationDepth::ColumnStore {
                persisted_rows.extend(loaded.rows);
            }
            if self.collection_generation(collection)? != options.current_generation {
                return Ok(Err(ColumnBatchScanFallbackReason::GenerationMismatch));
            }
        }
        Ok(Ok(persisted_rows))
    }

    fn column_batch_source_matches(
        &self,
        collection: &str,
        metadata: &ColumnBatchMetadata,
        persisted_rows: &[ColumnBatchRow],
    ) -> Result<bool, CassieError> {
        let mut documents = self.scan_documents(collection)?;
        documents.sort_by(|left, right| left.id.cmp(&right.id));
        if documents.len() != metadata.source_row_count || documents.len() != persisted_rows.len() {
            return Ok(false);
        }
        Ok(documents.iter().zip(persisted_rows).all(|(document, row)| {
            document.id == row.row_id
                && column_values(&document.payload, &metadata.fields) == row.values
        }))
    }
}

fn validate_segment_header(
    metadata: &ColumnBatchMetadata,
    segment: &crate::catalog::ColumnBatchSegmentMeta,
) -> Result<ValidationResult<()>, CassieError> {
    if metadata.fields.iter().any(|field| {
        !segment.summaries.keys().any(|stored| {
            cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(stored)
                == cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(field)
        })
    }) {
        return Ok(Err(ColumnBatchScanFallbackReason::SummaryMissing));
    }
    if summary_checksum(segment.row_count, &segment.summaries)? != segment.summary_checksum {
        return Ok(Err(ColumnBatchScanFallbackReason::SummaryChecksumMismatch));
    }
    Ok(Ok(()))
}

fn validate_segment_contents(
    metadata: &ColumnBatchMetadata,
    segment: &crate::catalog::ColumnBatchSegmentMeta,
    schema: &crate::row_blob::RowSchema,
    rows: &[ColumnBatchRow],
) -> ValidationResult<()> {
    if !valid_segment_rows(segment, rows) {
        return Err(ColumnBatchScanFallbackReason::SegmentManifestMismatch);
    }
    let recomputed = column_batch_summaries(rows, &metadata.fields, schema);
    if recomputed != segment.summaries {
        return Err(ColumnBatchScanFallbackReason::SummaryChecksumMismatch);
    }
    Ok(())
}

fn decode_latest_column_batch_metadata(raw: &[u8]) -> ValidationResult<ColumnBatchMetadata> {
    check_manifest_versions(raw)?;
    crate::column_batch_format_v1::decode_manifest(raw)
        .map_err(|_| ColumnBatchScanFallbackReason::InvalidMetadata)
}

fn check_manifest_versions(raw: &[u8]) -> ValidationResult<()> {
    if !crate::column_batch_format_v1::has_current_header(raw) {
        return Err(ColumnBatchScanFallbackReason::MetadataFormatMismatch);
    }
    let summary_version = raw
        .get(6..8)
        .and_then(|raw| <[u8; 2]>::try_from(raw).ok())
        .map(u16::from_le_bytes);
    let current_summary_version = u16::try_from(CURRENT_COLUMN_BATCH_SUMMARY_FORMAT_VERSION).ok();
    if summary_version != current_summary_version {
        return Err(ColumnBatchScanFallbackReason::SummaryFormatMismatch);
    }
    Ok(())
}

fn fallback(reason: ColumnBatchScanFallbackReason) -> ColumnBatchSummaryDecision {
    ColumnBatchSummaryDecision::Fallback(reason)
}

fn controlled_fallback(
    reason: ColumnBatchScanFallbackReason,
) -> ControlledColumnBatchSummaryDecision {
    ControlledColumnBatchSummaryDecision::Fallback(reason)
}

fn check_controls(controls: &StorageRequestContext<'_>) -> Result<(), CassieError> {
    if controls.is_canceled() {
        return Err(CassieError::QueryCanceled);
    }
    if controls.is_timed_out() {
        return Err(CassieError::DeadlineExceeded);
    }
    Ok(())
}

fn controlled_metadata_retained_bytes(key: &[u8], raw: &[u8]) -> Result<usize, CassieError> {
    raw.len()
        .checked_mul(8)
        .and_then(|bytes| bytes.checked_add(key.len()))
        .and_then(|bytes| bytes.checked_add(std::mem::size_of::<ColumnBatchMetadata>()))
        .ok_or_else(|| CassieError::ResourceLimit("column metadata size overflow".to_string()))
}

fn controlled_segment_retained_bytes(
    segment: &crate::catalog::ColumnBatchSegmentMeta,
) -> Result<usize, CassieError> {
    segment.field_chunks.values().try_fold(
        segment
            .row_ids
            .decoded_len
            .checked_add(segment.row_ids.encoded_len)
            .ok_or_else(|| {
                CassieError::ResourceLimit("column segment size overflow".to_string())
            })?,
        |bytes, chunk| {
            bytes
                .checked_add(chunk.decoded_len)
                .and_then(|bytes| bytes.checked_add(chunk.encoded_len))
                .ok_or_else(|| {
                    CassieError::ResourceLimit("column segment size overflow".to_string())
                })
        },
    )
}

fn stored_fields(fields: &[String]) -> BTreeSet<String> {
    fields
        .iter()
        .map(|field| cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(field))
        .collect()
}

pub(super) fn compatible_maintenance_manifest(
    raw: &[u8],
    index: &IndexMeta,
    row_schema: &RowSchema,
    generation: u64,
) -> Result<Option<ColumnBatchMetadata>, CassieError> {
    let Ok(metadata) = decode_manifest(raw) else {
        return Ok(None);
    };
    let compatible = metadata.metadata_format_version
        == CURRENT_COLUMN_BATCH_METADATA_FORMAT_VERSION
        && metadata.summary_format_version == CURRENT_COLUMN_BATCH_SUMMARY_FORMAT_VERSION
        && metadata.collection == index.collection
        && metadata.index_name == index.name
        && index.relation_id() == Some(row_schema.relation_id)
        && metadata.schema_version == row_schema.schema_version
        && metadata.fields == index.normalized_fields()
        && metadata.segment_size == column_index_segment_size(index)?
        && metadata.built_generation == generation
        && invalid_segment_manifest_reason(&metadata).is_none();
    Ok(compatible.then_some(metadata))
}

fn invalid_segment_manifest_reason(
    metadata: &ColumnBatchMetadata,
) -> Option<ColumnBatchScanFallbackReason> {
    if metadata.segments.iter().any(|segment| {
        segment.row_ids.codec_version != CURRENT_COLUMN_BATCH_CODEC_VERSION
            || segment
                .field_chunks
                .values()
                .any(|chunk| chunk.codec_version != CURRENT_COLUMN_BATCH_CODEC_VERSION)
    }) {
        return Some(ColumnBatchScanFallbackReason::SegmentCodecMismatch);
    }
    let Some(manifest_row_count) = metadata.segments.iter().try_fold(0usize, |total, segment| {
        total.checked_add(segment.row_count)
    }) else {
        return Some(ColumnBatchScanFallbackReason::SourceRowCountMismatch);
    };
    if manifest_row_count != metadata.source_row_count {
        return Some(ColumnBatchScanFallbackReason::SourceRowCountMismatch);
    }
    if metadata.source_row_count == 0 && !metadata.segments.is_empty() {
        return Some(ColumnBatchScanFallbackReason::SegmentManifestMismatch);
    }
    let Some(maximum_rows) = metadata.segment_size.checked_mul(2) else {
        return Some(ColumnBatchScanFallbackReason::SegmentManifestMismatch);
    };
    let mut ids = HashSet::with_capacity(metadata.segments.len());
    let structurally_valid = metadata
        .segments
        .iter()
        .enumerate()
        .all(|(position, segment)| {
            ids.insert(segment.segment_id)
                && segment.segment_id < metadata.next_segment_id
                && segment.revision > 0
                && segment.row_count > 0
                && segment.row_count <= maximum_rows
                && segment.row_id_start.is_some()
                && segment.row_ids.value_count == segment.row_count
                && segment.row_ids.null_count == 0
                && segment.field_chunks.len() == metadata.fields.len()
                && segment
                    .field_chunks
                    .values()
                    .all(|chunk| chunk.value_count == segment.row_count)
                && if position + 1 == metadata.segments.len() {
                    segment.row_id_end.is_none()
                } else {
                    segment.row_id_end == metadata.segments[position + 1].row_id_start
                }
        });
    if structurally_valid {
        None
    } else {
        Some(ColumnBatchScanFallbackReason::SegmentManifestMismatch)
    }
}

pub(super) fn expected_column_batch_keys(
    metadata: &ColumnBatchMetadata,
    relation_id: u64,
    index_id: u64,
) -> HashSet<Vec<u8>> {
    let chunk_count = metadata
        .segments
        .iter()
        .map(|segment| segment.field_chunks.len().saturating_add(1))
        .sum::<usize>();
    let mut keys = HashSet::with_capacity(chunk_count.saturating_add(1));
    keys.insert(Midge::column_batch_metadata_key(relation_id, index_id));
    for segment in &metadata.segments {
        keys.insert(Midge::column_batch_row_ids_key(
            relation_id,
            index_id,
            segment.segment_id,
            segment.revision,
        ));
        keys.extend(segment.field_chunks.keys().map(|field| {
            Midge::column_batch_field_key(
                relation_id,
                index_id,
                segment.segment_id,
                segment.revision,
                field,
            )
        }));
    }
    keys
}

fn valid_segment_rows(
    segment: &crate::catalog::ColumnBatchSegmentMeta,
    rows: &[ColumnBatchRow],
) -> bool {
    rows.len() == segment.row_count
        && rows.first().map(|row| &row.row_id) == segment.row_id_start.as_ref()
        && segment
            .row_id_end
            .as_ref()
            .is_none_or(|end| rows.last().is_some_and(|row| row.row_id < *end))
        && rows.windows(2).all(|pair| pair[0].row_id < pair[1].row_id)
}
