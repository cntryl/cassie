//! A healthy heap index is checked against one owning-family snapshot.
//! Only the manifest, schema and bounded ordered cursor outlive a segment.

mod physical_keys;

use std::mem::size_of;

use cassie_core::request::accounted::retained::{add, mul};
use cassie_core::request::RequestMemory;
use serde::Serialize;

use super::{
    column_values, controlled_metadata_retained_bytes, controlled_segment_retained_bytes,
    decode_latest_column_batch_metadata, load_column_batch_segment, validate_segment_contents,
    validate_segment_header, CassieError, ColumnBatchMetadata, ColumnBatchRow,
    ColumnBatchScanFallbackReason as Reason, ColumnBatchSummaryDecision, IndexMeta, Midge,
    StorageRequestContext, ValidationDepth,
};
use crate::adapter::column_batches::rebuild::column_batch_metadata_retained_bytes;
use crate::adapter::DataReadTransaction;
use crate::catalog::ColumnBatchSegmentMeta;
use crate::row_blob::RowSchema;

pub(super) enum StartupCheck {
    Ready,
    Debt(u64),
    Rebuild(Reason),
}

/// Totals and per-index high-water marks across successful heap audits.
#[derive(Default, Serialize)]
pub(in crate::adapter) struct StartupValidationMetrics {
    rows_checked: usize,
    segments_checked: usize,
    peak_segment_rows: usize,
    peak_source_rows: usize,
    peak_cleanup_keys: usize,
    manifest_bytes: usize,
    schema_bytes: usize,
    workspace_peak_bytes: usize,
}

impl StartupValidationMetrics {
    fn record(&mut self, check: &Self) {
        self.rows_checked = self.rows_checked.saturating_add(check.rows_checked);
        self.segments_checked = self.segments_checked.saturating_add(check.segments_checked);
        self.peak_segment_rows = self.peak_segment_rows.max(check.peak_segment_rows);
        self.peak_source_rows = self.peak_source_rows.max(check.peak_source_rows);
        self.peak_cleanup_keys = self.peak_cleanup_keys.max(check.peak_cleanup_keys);
        self.manifest_bytes = self.manifest_bytes.max(check.manifest_bytes);
        self.schema_bytes = self.schema_bytes.max(check.schema_bytes);
        self.workspace_peak_bytes = self.workspace_peak_bytes.max(check.workspace_peak_bytes);
    }
}

impl Midge {
    pub(super) fn validate_startup_index(
        &self,
        collection: &str,
        expected: &IndexMeta,
        fields: &[String],
        controls: &StorageRequestContext<'_>,
    ) -> Result<StartupCheck, CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        let generation = Self::load_collection_generation_from_tx(&tx, collection)?;
        if Self::column_batch_debt_in_snapshot(&tx, collection)? {
            return Ok(StartupCheck::Debt(generation));
        }
        let index = Self::lookup_index_from_tx(&tx, collection, &expected.name)?;
        let schema = Self::row_schema_from_descriptor_tx(&tx, collection)?;
        let relation = Self::load_collection_metadata_from_tx(&tx, collection)?;
        if index.as_ref() != Some(expected)
            || expected.relation_id() != Some(schema.relation_id)
            || relation
                .as_ref()
                .is_some_and(|meta| meta.storage_id != schema.relation_id)
        {
            return Err(CassieError::Parse(
                "column index definition or relation changed before reconciliation".into(),
            ));
        }
        // Authoritative column tables have no heap cursor. Keep their existing
        // comparison and repair behavior separate from the derived heap audit.
        if relation.is_some_and(|metadata| metadata.storage_mode.uses_column_store_storage()) {
            drop(tx);
            return match self.validate_column_batch_index(
                collection,
                expected,
                fields,
                ValidationDepth::ColumnStore,
            )? {
                ColumnBatchSummaryDecision::Ready(metadata) => {
                    let _ = self.garbage_collect_column_batch_revisions(expected, &metadata);
                    Ok(StartupCheck::Ready)
                }
                ColumnBatchSummaryDecision::Fallback(reason) => Ok(StartupCheck::Rebuild(reason)),
            };
        }
        let (relation_id, index_id) = Self::column_batch_storage_ids(expected)?;
        let key = Self::column_batch_metadata_key(relation_id, index_id);
        let Some(raw) = tx.get(&key).map_err(CassieError::from)? else {
            return Ok(StartupCheck::Rebuild(Reason::MissingMetadata));
        };
        let mut manifest_memory =
            controls.reserve_query_memory(controlled_metadata_retained_bytes(&key, &raw)?)?;
        let metadata = match decode_latest_column_batch_metadata(&raw) {
            Ok(metadata) => metadata,
            Err(reason) => return Ok(StartupCheck::Rebuild(reason)),
        };
        let manifest_bytes = column_batch_metadata_retained_bytes(&metadata)?;
        let retained = add(manifest_bytes, raw.len())?;
        if retained > manifest_memory.bytes() {
            manifest_memory.try_grow(retained - manifest_memory.bytes())?;
        } else {
            manifest_memory.shrink_to(retained);
        }
        let directory = controls.reserve_query_memory(
            cassie_core::request::accounted::retained::hash_table_bytes::<u64>(
                metadata.segments.len(),
            )?,
        )?;
        if let Err(reason) = self.validate_column_batch_contract(
            collection,
            expected,
            fields,
            &metadata,
            Some((generation, schema.schema_version)),
        )? {
            return Ok(StartupCheck::Rebuild(reason));
        }
        drop(directory);
        let workspace = RequestMemory::with_shared_budget(
            controls.query_memory_budget_bytes(),
            controls.memory(),
        );
        let scratch = StorageRequestContext::new(None, controls.interruption(), &workspace);
        let keys = physical_keys::Directory::new(&metadata, relation_id, index_id, controls)?;
        let obsolete = match keys.check(&tx, &scratch)? {
            Ok(obsolete) => obsolete,
            Err(reason) => return Ok(StartupCheck::Rebuild(reason)),
        };
        let mut check =
            match self.compare_heap_index(expected, &metadata, tx, schema, controls, &scratch)? {
                Ok(check) => check,
                Err(reason) => return Ok(StartupCheck::Rebuild(reason)),
            };
        check.manifest_bytes = manifest_bytes;
        if obsolete {
            check.peak_cleanup_keys = keys.cleanup(self, expected, &raw, controls, &scratch)?;
        }
        check.workspace_peak_bytes = workspace.peak_bytes();
        self.column_batch_operational_metrics
            .lock()
            .startup_validation
            .record(&check);
        Ok(StartupCheck::Ready)
    }

    fn compare_heap_index(
        &self,
        index: &IndexMeta,
        metadata: &ColumnBatchMetadata,
        tx: DataReadTransaction,
        schema: RowSchema,
        controls: &StorageRequestContext<'_>,
        scratch: &StorageRequestContext<'_>,
    ) -> Result<super::ValidationResult<StartupValidationMetrics>, CassieError> {
        let (mut cursor, schema_bytes) =
            Self::startup_ordered_row_cursor(&index.collection, schema, tx, controls, scratch)?;
        let mut check = StartupValidationMetrics {
            schema_bytes,
            ..StartupValidationMetrics::default()
        };
        for segment in &metadata.segments {
            scratch.check_interruption()?;
            let _memory = scratch.reserve_query_memory(segment_workspace_bytes(segment)?)?;
            if let Err(reason) = validate_segment_header(metadata, segment)? {
                return Ok(Err(reason));
            }
            let (tx, schema) = cursor.snapshot();
            let loaded = match load_column_batch_segment(tx, index, segment)? {
                Ok(loaded) => loaded,
                Err(reason) => return Ok(Err(reason)),
            };
            if let Err(reason) = validate_segment_contents(metadata, segment, schema, &loaded.rows)
            {
                return Ok(Err(reason));
            }
            check.segments_checked += 1;
            check.peak_segment_rows = check.peak_segment_rows.max(loaded.rows.len());
            for row in &loaded.rows {
                let Some(document) = cursor.next_accounted_document(self, scratch)? else {
                    return Ok(Err(Reason::SourceRowCountMismatch));
                };
                let document = document.document();
                if document.id != row.row_id
                    || column_values(&document.payload, &metadata.fields) != row.values
                {
                    return Ok(Err(Reason::SourceRowCountMismatch));
                }
                check.peak_source_rows = 1;
                check.rows_checked += 1;
            }
        }
        if cursor.next_accounted_document(self, scratch)?.is_some() {
            return Ok(Err(Reason::SourceRowCountMismatch));
        }
        Ok(Ok(check))
    }
}

/// Reserve the decoded row directory, the cloned field names, per-field
/// temporary vectors and the encoded and decoded payloads together.
fn segment_workspace_bytes(segment: &ColumnBatchSegmentMeta) -> Result<usize, CassieError> {
    use cassie_core::request::accounted::json::retained_btree_directory_bytes;

    let field_count = segment.field_chunks.len();
    let field_bytes = segment
        .field_chunks
        .keys()
        .try_fold(0, |bytes, field| add(bytes, field.len()))?;
    let values = retained_btree_directory_bytes(
        field_count,
        size_of::<String>() + size_of::<serde_json::Value>(),
    )?;
    let per_row = add(
        size_of::<ColumnBatchRow>() + size_of::<String>() + size_of::<serde_json::Value>(),
        add(values, field_bytes)?,
    )?;
    let payload = controlled_segment_retained_bytes(segment)?;
    Ok(add(mul(segment.row_count, per_row)?, mul(payload, 2)?)?)
}
