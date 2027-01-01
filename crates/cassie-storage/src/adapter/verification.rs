use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use cassie_core::types::DataType;

use super::{
    check_document_write_storage_failure_injection, check_projection_output_failure_point,
    encode_row, AdapterTransaction, CassieError, Midge, ProjectionMeta,
    ProjectionOutputFailurePoint, Query, RowSchema,
};

#[path = "verification/encoding.rs"]
mod encoding;
#[path = "verification/hash_in_commit.rs"]
mod hash_in_commit;
pub(super) use hash_in_commit::CommittedHashes;
#[path = "verification/hash_metadata.rs"]
mod hash_metadata;
#[path = "verification/hash_rebuild.rs"]
mod hash_rebuild;
pub(super) use hash_rebuild::{BufferedHashFinish, HashDebtCleanup, HashRefreshError};
#[path = "verification/row_record.rs"]
mod row_record;
#[path = "verification/snapshot.rs"]
mod snapshot;
pub use snapshot::ProjectionManifestSnapshot;
#[path = "verification/storage.rs"]
pub(super) mod storage;
use encoding::{digest_hex, write_json_canonical, write_option_str, write_str, write_u64};
use storage::{
    retry_storage_write, should_flush_projection_output_batch, write_range_hash_record_to_tx,
    write_ranges, write_root_hash_record_to_tx, write_row_hash_record_to_tx,
};

const ROW_HASH_ALGORITHM: &str = "cassie-fnv128";
const ROW_HASH_DIGEST_LENGTH: u16 = 16;
const CANONICAL_ENCODER_VERSION: u16 = 1;
const ROW_HASH_VERSION: u16 = 1;
const RANGE_HASH_VERSION: u16 = 1;
const ROOT_HASH_VERSION: u16 = 1;
const RANGE_SEGMENT_SIZE: usize = 256;
pub(super) const PROJECTION_OUTPUT_WRITE_BATCH_SIZE: usize = 1_000;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StoredHashState {
    Current,
    Stale,
    Incomplete,
    Incompatible,
    Empty,
    Tombstone,
}

impl StoredHashState {
    fn as_projection_state(&self) -> crate::catalog::ProjectionVerificationState {
        match self {
            Self::Current => crate::catalog::ProjectionVerificationState::Current,
            Self::Stale => crate::catalog::ProjectionVerificationState::Stale,
            Self::Incomplete => crate::catalog::ProjectionVerificationState::Incomplete,
            Self::Incompatible => crate::catalog::ProjectionVerificationState::Incompatible,
            Self::Empty => crate::catalog::ProjectionVerificationState::Empty,
            Self::Tombstone => crate::catalog::ProjectionVerificationState::Missing,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct RowHashRecord {
    pub projection_id: String,
    pub version_id: Option<String>,
    pub collection: String,
    pub schema_epoch: u64,
    pub row_id: String,
    pub algorithm: String,
    pub digest_length: u16,
    pub canonical_encoder_version: u16,
    pub row_hash_version: u16,
    pub digest: String,
    pub state: StoredHashState,
    pub computed_ms: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RangeHashRecord {
    pub projection_id: String,
    pub version_id: Option<String>,
    pub collection: String,
    pub schema_epoch: u64,
    pub range_id: u64,
    pub first_row_id: Option<String>,
    pub last_row_id: Option<String>,
    pub row_count: u64,
    pub algorithm: String,
    pub digest_length: u16,
    pub canonical_encoder_version: u16,
    pub row_hash_version: u16,
    pub range_hash_version: u16,
    pub segment_size: u64,
    pub digest: String,
    pub state: StoredHashState,
    pub computed_ms: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RootHashRecord {
    pub projection_id: String,
    pub version_id: Option<String>,
    pub collection: String,
    pub schema_epoch: u64,
    #[serde(default)]
    pub built_generation: u64,
    pub row_count: u64,
    pub range_count: u64,
    pub algorithm: String,
    pub digest_length: u16,
    pub canonical_encoder_version: u16,
    pub row_hash_version: u16,
    pub range_hash_version: u16,
    pub root_hash_version: u16,
    pub digest: String,
    pub state: StoredHashState,
    pub computed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct IntegrityCheckReport {
    pub state: crate::catalog::ProjectionVerificationState,
    pub checked_components: Vec<String>,
    pub skipped_components: Vec<String>,
    pub mismatch_count: u64,
    pub missing_count: u64,
    pub stale_count: u64,
    pub repairable: bool,
    pub elapsed_ms: u64,
    pub last_error: Option<String>,
}

impl Midge {
    pub fn hash_algorithm_metadata(&self) -> crate::catalog::ProjectionHashAlgorithmMeta {
        hash_algorithm_metadata()
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn row_hash(
        &self,
        collection: &str,
        row_id: &str,
    ) -> Result<Option<RowHashRecord>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        require_complete_hashes(&tx, &collection)?;
        let Some(raw) = tx
            .get(&Self::row_hash_key(&collection, row_id))
            .map_err(CassieError::from)?
        else {
            return Ok(None);
        };
        row_record::decode(&collection, row_id, &raw)
            .map(Some)
            .ok_or_else(|| CassieError::Parse("invalid row hash metadata".to_owned()))
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn list_row_hashes(&self, collection: &str) -> Result<Vec<RowHashRecord>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        require_complete_hashes(&tx, &collection)?;
        let entries = super::collect_scan(
            tx.scan(&Query::new().prefix(Self::row_hash_prefix(&collection).into()))
                .map_err(CassieError::from)?,
        )?;
        // Keys end in the row id, so the scan is already in row order.
        Ok(entries
            .iter()
            .filter_map(|(key, value)| {
                row_record::decode(&collection, row_record::row_id(&collection, key)?, value)
            })
            .collect())
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn list_range_hashes(&self, collection: &str) -> Result<Vec<RangeHashRecord>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        require_complete_hashes(&tx, &collection)?;
        let entries = super::collect_scan(
            tx.scan(&Query::new().prefix(Self::range_hash_prefix(&collection).into()))
                .map_err(CassieError::from)?,
        )?;
        let mut out = Vec::with_capacity(entries.len());
        for (_key, raw_value) in entries {
            let Ok(record) = serde_json::from_slice::<RangeHashRecord>(&raw_value) else {
                continue;
            };
            out.push(record);
        }
        out.sort_by_key(|record| record.range_id);
        Ok(out)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn root_hash(&self, collection: &str) -> Result<Option<RootHashRecord>, CassieError> {
        self.root_hash_observation(collection).map(|(_, root)| root)
    }

    /// Returns whether hash publication is pending and any visible root from the
    /// same read snapshot. Pending hash debt always suppresses the root.
    ///
    /// # Errors
    ///
    /// Returns an error when storage cannot read the debt or root.
    #[doc(hidden)]
    pub fn root_hash_observation(
        &self,
        collection: &str,
    ) -> Result<(bool, Option<RootHashRecord>), CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        if has_hash_debt(&tx, &collection)? {
            return Ok((true, None));
        }
        Ok((false, snapshot::read_root(&tx, &collection)?))
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn compute_expected_row_hash(
        &self,
        collection: &str,
        row_id: &str,
        payload: &serde_json::Value,
    ) -> Result<RowHashRecord, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let row_schema = self.row_schema(&collection)?;
        Ok(compute_row_hash_record(
            &collection,
            &collection,
            None,
            &row_schema,
            row_id,
            payload,
        ))
    }

    ///
    /// # Errors
    /// Returns an error when rows cannot be encoded or the output transaction cannot be committed.
    pub fn write_fresh_projection_output_rows(
        &self,
        collection: &str,
        documents: Vec<(String, serde_json::Value)>,
    ) -> Result<(super::documents::DocumentWriteBatchReport, RootHashRecord), CassieError> {
        let collection = self.canonical_collection_name(collection);
        if self.collection_uses_column_store(&collection)? {
            return Err(CassieError::Unsupported(
                "projection output rows require row storage".to_string(),
            ));
        }
        let row_schema = self.row_schema(&collection)?;
        let generation = self.collection_generation(&collection)?;
        let mut report = super::documents::DocumentWriteBatchReport::default();
        let mut records = Vec::with_capacity(documents.len());
        let mut encoded_rows = Vec::with_capacity(documents.len());

        for (id, payload) in documents {
            let row_blob = encode_row(&row_schema, &payload)?;
            // Verification hashes a row as it reads back, where a timestamp or
            // an array can have another form than the query gave.
            let stored = crate::adapter::error::decode_row_with_hooks(
                &row_schema,
                &row_blob,
                &self.value_hooks(),
            )?;
            let record =
                compute_row_hash_record(&collection, &collection, None, &row_schema, &id, &stored);

            report.ids.push(id.clone());
            report.row_delta = report.row_delta.saturating_add(1);
            report.stats.row_puts = report.stats.row_puts.saturating_add(1);
            report.stats.metadata_puts = report.stats.metadata_puts.saturating_add(1);
            encoded_rows.push((id, row_blob));
            records.push(record);
        }

        let batch_count = encoded_rows
            .len()
            .div_ceil(PROJECTION_OUTPUT_WRITE_BATCH_SIZE);
        for (batch_index, range) in
            write_ranges(encoded_rows.len(), PROJECTION_OUTPUT_WRITE_BATCH_SIZE).enumerate()
        {
            retry_storage_write(self, || {
                let mut tx = self.begin_data_rw_tx_for(&collection)?;
                for index in range.clone() {
                    let (id, row_blob) = &encoded_rows[index];
                    tx.put(
                        Self::row_key(row_schema.relation_id, id),
                        row_blob.clone(),
                        None,
                    )
                    .map_err(CassieError::from)?;
                    write_row_hash_record_to_tx(&mut tx, &records[index])?;
                }
                if let Err(error) = check_document_write_storage_failure_injection() {
                    tx.rollback().map_err(CassieError::from)?;
                    return Err(error);
                }
                tx.commit(self.write_options_buffered())
                    .map_err(CassieError::from)
            })?;
            report.stats.batch_flushes = report.stats.batch_flushes.saturating_add(1);
            if should_flush_projection_output_batch(batch_index + 1, batch_count) {
                self.flush_data_family_for_collection(&collection)?;
            }
        }
        check_projection_output_failure_point(ProjectionOutputFailurePoint::AfterRowBatches)?;

        records.sort_by_key(|record| record.row_id.clone());
        let ranges =
            build_range_hash_records(&collection, None, row_schema.schema_version, &records);
        let root = build_root_hash_record(
            &collection,
            None,
            row_schema.schema_version,
            generation,
            &records,
            &ranges,
        );

        retry_storage_write(self, || {
            let mut tx = self.begin_data_rw_tx_for(&collection)?;
            for record in &ranges {
                write_range_hash_record_to_tx(&mut tx, record)?;
            }
            write_root_hash_record_to_tx(&mut tx, &root)?;
            if let Err(error) = check_document_write_storage_failure_injection() {
                tx.rollback().map_err(CassieError::from)?;
                return Err(error);
            }
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)
        })?;
        report.stats.batch_flushes = report.stats.batch_flushes.saturating_add(1);

        self.update_projection_hash_metadata(&collection, &records, &ranges, &root)?;
        check_projection_output_failure_point(ProjectionOutputFailurePoint::AfterHashPublication)?;
        Ok((report, root))
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn projection_hash_summary(
        &self,
        collection: &str,
    ) -> Result<Option<crate::catalog::ProjectionHashMeta>, CassieError> {
        let Some(root) = self.root_hash(collection)? else {
            return Ok(None);
        };
        let row_count = root.row_count;
        let range_count = root.range_count;
        Ok(Some(crate::catalog::ProjectionHashMeta {
            algorithm: hash_algorithm_metadata(),
            rows: crate::catalog::ProjectionHashCoverageMeta {
                state: root.state.as_projection_state(),
                row_count,
                range_count: 0,
                source_checkpoint: None,
                projection_version_id: root.version_id.clone(),
                last_computed_ms: Some(root.computed_ms),
                digest: None,
                last_error: None,
            },
            ranges: crate::catalog::ProjectionHashCoverageMeta {
                state: root.state.as_projection_state(),
                row_count,
                range_count,
                source_checkpoint: None,
                projection_version_id: root.version_id.clone(),
                last_computed_ms: Some(root.computed_ms),
                digest: None,
                last_error: None,
            },
            root: crate::catalog::ProjectionHashCoverageMeta {
                state: root.state.as_projection_state(),
                row_count,
                range_count,
                source_checkpoint: None,
                projection_version_id: root.version_id,
                last_computed_ms: Some(root.computed_ms),
                digest: Some(root.digest),
                last_error: None,
            },
        }))
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn verify_projection_integrity(
        &self,
        collection: &str,
        hashes: bool,
        indexes: bool,
        metadata: bool,
    ) -> Result<IntegrityCheckReport, CassieError> {
        let started = std::time::Instant::now();
        let mut checked_components = Vec::new();
        let mut skipped_components = Vec::new();
        let mut stats = IntegrityCounts::default();
        let mut last_error = verify_projection_metadata_component(
            self,
            collection,
            metadata,
            &mut checked_components,
            &mut skipped_components,
            &mut stats,
        )?;
        let column_violations =
            verify_column_rows_component(self, collection, &mut checked_components, &mut stats)?;
        if column_violations.is_empty() {
            verify_projection_hash_component(
                self,
                collection,
                hashes,
                &mut checked_components,
                &mut skipped_components,
                &mut stats,
            )?;
        } else {
            // Hashes read every row, and the rows are already known to be corrupt.
            skipped_components.push("hashes".to_string());
            last_error = last_error.or_else(|| column_violations.into_iter().next());
        }
        verify_projection_index_component(
            self,
            collection,
            indexes,
            &mut checked_components,
            &mut skipped_components,
            &mut stats,
        )?;

        let failed = stats.mismatches > 0 || stats.missing > 0 || stats.stale > 0;
        Ok(IntegrityCheckReport {
            state: if failed {
                crate::catalog::ProjectionVerificationState::Failed
            } else {
                crate::catalog::ProjectionVerificationState::Verified
            },
            checked_components,
            skipped_components,
            mismatch_count: stats.mismatches,
            missing_count: stats.missing,
            stale_count: stats.stale,
            repairable: stats.missing > 0 || stats.stale > 0,
            elapsed_ms: duration_ms(started.elapsed()),
            last_error,
        })
    }

    /// Hash the authoritative encoding, including the same JSON decoding hooks
    /// and canonical typed fields used when the row is read back.
    pub(super) fn hash_encoded_document(
        tx: &AdapterTransaction,
        collection: &str,
        row_id: &str,
        row_schema: &RowSchema,
        encoded: &[u8],
    ) -> Result<RowHashRecord, CassieError> {
        let canonical =
            crate::adapter::error::decode_row_with_hooks(row_schema, encoded, tx.value_hooks())?;
        Ok(compute_row_hash_record(
            collection, collection, None, row_schema, row_id, &canonical,
        ))
    }

    /// The fresh loaders own the row blob and do not have a row failpoint.
    pub(super) fn write_fresh_row_and_hash(
        tx: &mut AdapterTransaction,
        collection: &str,
        row_id: &str,
        row_schema: &RowSchema,
        encoded: Vec<u8>,
    ) -> Result<(), CassieError> {
        let hash = Self::hash_encoded_document(tx, collection, row_id, row_schema, &encoded);
        tx.put(Self::row_key(row_schema.relation_id, row_id), encoded, None)
            .map_err(CassieError::from)?;
        write_row_hash_record_to_tx(tx, &hash?)
    }

    pub(crate) fn delete_document_hash_to_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        row_id: &str,
    ) -> Result<(), CassieError> {
        tx.delete(Self::row_hash_key(collection, row_id))
            .map_err(CassieError::from)?;
        Ok(())
    }

    fn mark_projection_hashes_stale(
        &self,
        collection: &str,
        row_count: u64,
    ) -> Result<(), CassieError> {
        let mut metadata = self
            .projection_metadata(collection)?
            .unwrap_or_else(|| ProjectionMeta::new(collection, 1));
        Self::populate_stale_projection_hash_metadata(&mut metadata, row_count);
        #[cfg(feature = "replay-benchmark-observation")]
        {
            self.put_projection_metadata_for_hash_stage(
                &metadata,
                super::native_metrics::HashCommitStage::StaleMetadata,
            )
        }
        #[cfg(not(feature = "replay-benchmark-observation"))]
        {
            self.put_projection_metadata(&metadata)
        }
    }

    fn populate_stale_projection_hash_metadata(metadata: &mut ProjectionMeta, row_count: u64) {
        metadata.hashes.algorithm = hash_algorithm_metadata();
        metadata.hashes.rows.state = if row_count == 0 {
            crate::catalog::ProjectionVerificationState::Empty
        } else {
            crate::catalog::ProjectionVerificationState::Current
        };
        metadata.hashes.rows.row_count = row_count;
        metadata.hashes.rows.last_computed_ms = Some(now_ms());
        metadata.hashes.ranges.state = crate::catalog::ProjectionVerificationState::Stale;
        metadata.hashes.ranges.row_count = row_count;
        metadata.hashes.root.state = crate::catalog::ProjectionVerificationState::Stale;
        metadata.hashes.root.row_count = row_count;
        metadata.hashes.root.last_computed_ms = Some(now_ms());
    }
}

fn has_hash_debt(tx: &AdapterTransaction, collection: &str) -> Result<bool, CassieError> {
    tx.get(&Midge::maintenance_debt_key(
        collection,
        super::maintenance::PROJECTION_HASH_ARTIFACT,
    ))
    .map(|value| value.is_some())
    .map_err(CassieError::from)
}

pub(super) fn require_complete_hashes(
    tx: &AdapterTransaction,
    collection: &str,
) -> Result<(), CassieError> {
    if has_hash_debt(tx, collection)? {
        return Err(CassieError::Execution(format!(
            "projection hashes are incomplete for '{collection}': maintenance is pending"
        )));
    }
    Ok(())
}

fn hash_algorithm_metadata() -> crate::catalog::ProjectionHashAlgorithmMeta {
    crate::catalog::ProjectionHashAlgorithmMeta {
        algorithm: ROW_HASH_ALGORITHM.to_string(),
        digest_length: ROW_HASH_DIGEST_LENGTH,
        canonical_encoder_version: CANONICAL_ENCODER_VERSION,
        hash_version: ROW_HASH_VERSION,
    }
}

/// The name of a type in the input of a row hash. Hashes are stored, so it never
/// changes: a character type without a length keeps its first name.
fn hashed_type_name(data_type: &DataType) -> String {
    match data_type {
        DataType::Char { length: None } => "char".to_owned(),
        DataType::Array(element) => format!("{}[]", hashed_type_name(element)),
        other => other.type_name(),
    }
}

fn compute_row_hash_record(
    collection: &str,
    projection_id: &str,
    version_id: Option<&str>,
    row_schema: &RowSchema,
    row_id: &str,
    payload: &serde_json::Value,
) -> RowHashRecord {
    let mut input = Vec::new();
    write_str("row", &mut input);
    write_str(projection_id, &mut input);
    write_option_str(version_id, &mut input);
    write_str(collection, &mut input);
    write_u64(u64::from(row_schema.schema_version), &mut input);
    write_str(row_id, &mut input);

    let object = payload.as_object();
    for field in row_schema.active_fields_by_id() {
        write_u64(u64::from(field.field_id), &mut input);
        write_str(&hashed_type_name(&field.data_type), &mut input);
        match object.and_then(|object| object.get(&field.name)) {
            Some(value) if value.is_null() => input.push(b'N'),
            Some(value) => {
                input.push(b'V');
                write_json_canonical(value, &mut input);
            }
            None => input.push(b'M'),
        }
    }

    RowHashRecord {
        projection_id: projection_id.to_string(),
        version_id: version_id.map(str::to_string),
        collection: collection.to_string(),
        schema_epoch: u64::from(row_schema.schema_version),
        row_id: row_id.to_string(),
        algorithm: ROW_HASH_ALGORITHM.to_string(),
        digest_length: ROW_HASH_DIGEST_LENGTH,
        canonical_encoder_version: CANONICAL_ENCODER_VERSION,
        row_hash_version: ROW_HASH_VERSION,
        digest: digest_hex(&input),
        state: StoredHashState::Current,
        computed_ms: now_ms(),
    }
}

#[derive(Default)]
struct IntegrityCounts {
    mismatches: u64,
    missing: u64,
    stale: u64,
}

fn verify_projection_metadata_component(
    midge: &Midge,
    collection: &str,
    metadata: bool,
    checked_components: &mut Vec<String>,
    skipped_components: &mut Vec<String>,
    stats: &mut IntegrityCounts,
) -> Result<Option<String>, CassieError> {
    if !metadata {
        skipped_components.push("metadata".to_string());
        return Ok(None);
    }
    checked_components.push("metadata".to_string());
    if midge.projection_metadata(collection)?.is_none() {
        stats.missing += 1;
        return Ok(Some("projection metadata is missing".to_string()));
    }
    Ok(None)
}

/// Verifies a column table's field keys against its live markers (`XX001`
/// conditions). Row tables have nothing to check here.
fn verify_column_rows_component(
    midge: &Midge,
    collection: &str,
    checked_components: &mut Vec<String>,
    stats: &mut IntegrityCounts,
) -> Result<Vec<String>, CassieError> {
    if !midge.collection_uses_column_store(collection)? {
        return Ok(Vec::new());
    }
    checked_components.push("column_rows".to_string());
    let violations = midge.verify_column_store_rows(collection)?;
    stats.mismatches = stats
        .mismatches
        .saturating_add(u64::try_from(violations.len()).unwrap_or(u64::MAX));
    Ok(violations)
}

fn verify_projection_hash_component(
    midge: &Midge,
    collection: &str,
    hashes: bool,
    checked_components: &mut Vec<String>,
    skipped_components: &mut Vec<String>,
    stats: &mut IntegrityCounts,
) -> Result<(), CassieError> {
    if !hashes {
        skipped_components.push("hashes".to_string());
        return Ok(());
    }
    checked_components.push("hashes".to_string());

    let row_schema = midge.row_schema(collection)?;
    let documents = midge.scan_documents(collection)?;
    let stored = midge
        .list_row_hashes(collection)?
        .into_iter()
        .map(|record| (record.row_id.clone(), record))
        .collect::<BTreeMap<_, _>>();
    let mut expected_rows = Vec::with_capacity(documents.len());
    for document in &documents {
        let expected = compute_row_hash_record(
            collection,
            collection,
            None,
            &row_schema,
            &document.id,
            &document.payload,
        );
        match stored.get(&document.id) {
            Some(actual) if actual.digest == expected.digest => {
                if actual.state != StoredHashState::Current {
                    stats.stale += 1;
                }
            }
            Some(_) => stats.mismatches += 1,
            None => stats.missing += 1,
        }
        expected_rows.push(expected);
    }

    let ranges = midge.list_range_hashes(collection)?;
    let root = midge.root_hash(collection)?;
    if documents.is_empty() {
        if root.is_none() {
            stats.missing += 1;
        }
        return Ok(());
    }
    if ranges.is_empty() {
        stats.missing += 1;
    }
    let generation = midge.collection_generation(collection)?;
    let root_digest = |rows: &[RowHashRecord]| {
        let ranges = build_range_hash_records(collection, None, row_schema.schema_version, rows);
        build_root_hash_record(
            collection,
            None,
            row_schema.schema_version,
            generation,
            rows,
            &ranges,
        )
        .digest
    };
    match root {
        // A damaged row or row hash is counted above. The root is damaged only
        // when it fits neither the stored hashes nor the rows.
        Some(actual) => {
            let stored_rows = stored.values().cloned().collect::<Vec<_>>();
            if actual.digest != root_digest(&stored_rows) {
                expected_rows.sort_by(|left, right| left.row_id.cmp(&right.row_id));
                if actual.digest != root_digest(&expected_rows) {
                    stats.mismatches += 1;
                }
            }
        }
        None => stats.missing += 1,
    }
    Ok(())
}

fn verify_projection_index_component(
    midge: &Midge,
    collection: &str,
    indexes: bool,
    checked_components: &mut Vec<String>,
    skipped_components: &mut Vec<String>,
    stats: &mut IntegrityCounts,
) -> Result<(), CassieError> {
    if !indexes {
        skipped_components.push("indexes".to_string());
        return Ok(());
    }
    checked_components.push("indexes".to_string());
    let indexes = midge
        .list_indexes()?
        .into_iter()
        .filter(|index| index.collection == collection)
        .collect::<Vec<_>>();
    let vector_indexes = midge.list_vector_indexes_canonical()?;
    let vector_indexes = vector_indexes
        .into_iter()
        .filter(|index| index.collection == collection)
        .collect::<Vec<_>>();
    if indexes.is_empty() && vector_indexes.is_empty() {
        skipped_components.push("index_entries".to_string());
        return Ok(());
    }

    let generation = midge.collection_generation(collection)?;
    for index in &indexes {
        if index.kind != crate::catalog::IndexKind::Column {
            continue;
        }
        match midge.get_column_batch_metadata(collection, &index.name)? {
            Some(metadata) if metadata.built_generation == generation => {}
            Some(_) => stats.stale = stats.stale.saturating_add(1),
            None => stats.missing = stats.missing.saturating_add(1),
        }
    }
    for index in &vector_indexes {
        if index.metadata.index_type == crate::embeddings::VectorIndexType::BruteForce {
            continue;
        }
        if midge
            .get_vector_index_state(collection, &index.field)?
            .is_none()
        {
            stats.missing = stats.missing.saturating_add(1);
        }
    }
    Ok(())
}

fn build_range_hash_records(
    collection: &str,
    version_id: Option<&str>,
    schema_epoch: u32,
    rows: &[RowHashRecord],
) -> Vec<RangeHashRecord> {
    rows.chunks(RANGE_SEGMENT_SIZE)
        .enumerate()
        .map(|(index, chunk)| {
            let mut input = Vec::new();
            write_str("range", &mut input);
            write_str(collection, &mut input);
            write_option_str(version_id, &mut input);
            write_u64(u64::from(schema_epoch), &mut input);
            write_u64(index as u64, &mut input);
            write_u64(RANGE_SEGMENT_SIZE as u64, &mut input);
            for row in chunk {
                write_str(&row.row_id, &mut input);
                write_str(&row.digest, &mut input);
            }
            RangeHashRecord {
                projection_id: collection.to_string(),
                version_id: version_id.map(str::to_string),
                collection: collection.to_string(),
                schema_epoch: u64::from(schema_epoch),
                range_id: index as u64,
                first_row_id: chunk.first().map(|record| record.row_id.clone()),
                last_row_id: chunk.last().map(|record| record.row_id.clone()),
                row_count: chunk.len() as u64,
                algorithm: ROW_HASH_ALGORITHM.to_string(),
                digest_length: ROW_HASH_DIGEST_LENGTH,
                canonical_encoder_version: CANONICAL_ENCODER_VERSION,
                row_hash_version: ROW_HASH_VERSION,
                range_hash_version: RANGE_HASH_VERSION,
                segment_size: RANGE_SEGMENT_SIZE as u64,
                digest: digest_hex(&input),
                state: StoredHashState::Current,
                computed_ms: now_ms(),
            }
        })
        .collect()
}

fn build_root_hash_record(
    collection: &str,
    version_id: Option<String>,
    schema_epoch: u32,
    built_generation: u64,
    rows: &[RowHashRecord],
    ranges: &[RangeHashRecord],
) -> RootHashRecord {
    let mut input = Vec::new();
    write_str("root", &mut input);
    write_str(collection, &mut input);
    write_option_str(version_id.as_deref(), &mut input);
    write_u64(u64::from(schema_epoch), &mut input);
    write_u64(rows.len() as u64, &mut input);
    write_u64(ranges.len() as u64, &mut input);
    if ranges.is_empty() {
        write_str("empty", &mut input);
    }
    for range in ranges {
        write_u64(range.range_id, &mut input);
        write_str(&range.digest, &mut input);
    }
    RootHashRecord {
        projection_id: collection.to_string(),
        version_id,
        collection: collection.to_string(),
        schema_epoch: u64::from(schema_epoch),
        built_generation,
        row_count: rows.len() as u64,
        range_count: ranges.len() as u64,
        algorithm: ROW_HASH_ALGORITHM.to_string(),
        digest_length: ROW_HASH_DIGEST_LENGTH,
        canonical_encoder_version: CANONICAL_ENCODER_VERSION,
        row_hash_version: ROW_HASH_VERSION,
        range_hash_version: RANGE_HASH_VERSION,
        root_hash_version: ROOT_HASH_VERSION,
        digest: digest_hex(&input),
        state: if rows.is_empty() {
            StoredHashState::Empty
        } else {
            StoredHashState::Current
        },
        computed_ms: now_ms(),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            duration.as_millis().try_into().unwrap_or(u64::MAX)
        })
}

fn duration_ms(duration: std::time::Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "verification/damage_tests.rs"]
mod damage_tests;
