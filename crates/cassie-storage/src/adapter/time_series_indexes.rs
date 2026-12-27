use cntryl_midge::Query;
use time::Duration as TimeDuration;

use cassie_core::types::temporal::timestamp_instant;

use super::{
    check_document_write_failure_point, encode_row, key_encoding, CassieError,
    DocumentWriteFailurePoint, Midge, RowDecode, Uuid,
};
use crate::catalog::{IndexKind, IndexMeta};

#[path = "time_series_indexes/currency.rs"]
mod currency;
#[path = "time_series_indexes/metadata.rs"]
mod metadata;
#[path = "time_series_indexes/repair.rs"]
mod repair;
#[path = "time_series_indexes/restart.rs"]
mod restart;
use metadata::{BucketIdentity, TimeSeriesManifest};
#[path = "time_series_indexes/controlled.rs"]
mod controlled;
#[path = "time_series_indexes/oldest.rs"]
mod oldest;
pub use controlled::{
    ControlledTimeSeriesDocumentScanOutcome, ControlledTimeSeriesDocumentScanReport,
    ControlledTimeSeriesIndexScanOutcome, ControlledTimeSeriesIndexScanReport, RollupSourceRead,
};
pub use oldest::{OldestTimeSeriesEntries, OldestTimeSeriesEntriesOutcome};

pub(crate) const INCOMPLETE_BUCKET_MEMBERSHIP: &str = "incomplete-bucket-membership";
pub(crate) const DANGLING_BUCKET_MEMBERSHIP: &str = "dangling-bucket-membership";
pub(crate) const MISSING_BUCKET_METADATA: &str = "missing-bucket-metadata";
pub(crate) const STALE_BUCKET_METADATA: &str = "stale-bucket-metadata";
pub(crate) const CORRUPT_BUCKET_METADATA: &str = "corrupt-bucket-metadata";

#[derive(Debug, Clone)]
pub struct TimeSeriesIndexScanHit {
    pub id: String,
    pub bucket_key: String,
    /// Seconds and nanoseconds since the Unix epoch, as
    /// [`timestamp_instant`] reads the stored value.
    pub instant: (i64, u32),
    entry_key: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TimeSeriesIndexEntry {
    key: Vec<u8>,
    bucket: BucketIdentity,
}

struct DecodedTimeSeriesHits {
    hits: Vec<TimeSeriesIndexScanHit>,
    observed_counts: std::collections::BTreeMap<BucketIdentity, u64>,
}

fn decode_time_series_hits(
    scan: Vec<(Vec<u8>, Vec<u8>)>,
    data_prefix: &[u8],
    index_name: &str,
) -> Result<DecodedTimeSeriesHits, CassieError> {
    let mut seen_ids = std::collections::BTreeSet::new();
    let mut observed_counts = std::collections::BTreeMap::<BucketIdentity, u64>::new();
    let mut hits = Vec::new();
    for (key, raw_value) in scan {
        if !raw_value.is_empty() {
            return Err(CassieError::Parse(
                "time-series index values must be empty".to_string(),
            ));
        }
        let (partition, bucket_seconds, timestamp_seconds, timestamp_nanos, id) =
            key_encoding::decode_time_series_entry_key(&key, data_prefix).ok_or_else(|| {
                CassieError::Parse(format!("invalid time-series index key for '{index_name}'"))
            })?;
        if timestamp_nanos >= 1_000_000_000 {
            return Err(CassieError::Parse("invalid timestamp".to_string()));
        }
        if !seen_ids.insert(id.clone()) {
            return Err(CassieError::Parse(
                "duplicate time-series membership id".to_string(),
            ));
        }
        let bucket = BucketIdentity {
            partition: partition.clone(),
            start_seconds: bucket_seconds,
        };
        let count = observed_counts.entry(bucket).or_default();
        *count = count.saturating_add(1);
        hits.push(TimeSeriesIndexScanHit {
            id,
            bucket_key: format!("{partition}\t{bucket_seconds}"),
            instant: (timestamp_seconds, timestamp_nanos),
            entry_key: key,
        });
    }
    Ok(DecodedTimeSeriesHits {
        hits,
        observed_counts,
    })
}

fn time_series_scan_query(
    relation_id: u64,
    index_id: u64,
    partition_key: Option<&str>,
    lower_bucket_seconds: Option<i64>,
    upper_bucket_seconds: Option<i64>,
) -> Query {
    let Some(partition_key) = partition_key else {
        return Query::new()
            .prefix(key_encoding::time_series_index_data_prefix(relation_id, index_id).into());
    };
    let prefix =
        key_encoding::time_series_index_partition_prefix(relation_id, index_id, partition_key);
    let mut query = Query::new().prefix(prefix.into());
    if let Some(lower) = lower_bucket_seconds {
        query = query.start_key(
            key_encoding::time_series_index_bucket_bound_key(
                relation_id,
                index_id,
                partition_key,
                lower,
            )
            .into(),
        );
    }
    if let Some(upper) = upper_bucket_seconds {
        query = query.end_key(
            key_encoding::time_series_index_bucket_bound_key(
                relation_id,
                index_id,
                partition_key,
                upper,
            )
            .into(),
        );
    }
    query
}

/// Batches of a build between two flushes.
const BUILD_FLUSH_INTERVAL_BATCHES: usize = 10;

type BucketCounts = std::collections::BTreeMap<BucketIdentity, u64>;

/// The keys of the entries that `rows` have in `index`, which it adds to `counts`.
fn entry_keys(
    index: &IndexMeta,
    rows: &[super::DocumentRef],
    counts: &mut BucketCounts,
) -> Result<Vec<Vec<u8>>, CassieError> {
    let mut keys = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(entry) = Midge::time_series_index_entry(index, &row.id, &row.payload)? {
            let count = counts.entry(entry.bucket).or_default();
            *count = count.checked_add(1).ok_or_else(|| {
                CassieError::ResourceLimit("time-series bucket count overflow".to_string())
            })?;
            keys.push(entry.key);
        }
    }
    Ok(keys)
}

impl Midge {
    /// Load documents for a newly-created time-series fixture collection.
    ///
    /// This skips replacement checks and non-time-series secondary-index maintenance; callers must
    /// only use it for fresh row-store collections whose secondary indexes are time-series indexes.
    ///
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn put_fresh_time_series_documents(
        &self,
        collection: &str,
        documents: Vec<(Option<String>, serde_json::Value)>,
    ) -> Result<Vec<String>, CassieError> {
        if documents.is_empty() {
            return Ok(Vec::new());
        }
        let collection = self.canonical_collection_name(collection);
        if self.collection_uses_column_store(&collection)? {
            return Err(CassieError::Unsupported(
                "fresh time-series document load requires row storage".to_string(),
            ));
        }
        if self
            .list_vector_indexes_canonical()?
            .iter()
            .any(|index| index.collection.eq_ignore_ascii_case(&collection))
        {
            return Err(CassieError::Unsupported(
                "fresh time-series document load does not maintain vector indexes".to_string(),
            ));
        }

        let indexes = self
            .list_indexes()?
            .into_iter()
            .filter(|index| index.collection.eq_ignore_ascii_case(&collection))
            .collect::<Vec<_>>();
        if indexes
            .iter()
            .any(|index| index.kind != IndexKind::TimeSeries)
        {
            return Err(CassieError::Unsupported(
                "fresh time-series document load only maintains time-series indexes".to_string(),
            ));
        }

        let schema = self
            .collection_schema(&collection)
            .ok_or_else(|| CassieError::CollectionNotFound(collection.clone()))?;
        let row_schema = self.row_schema(&collection)?;
        let write_gate = self.collection_write_gate(&collection);
        let _write_guard = write_gate.lock();
        let (family, publication) = self.data_epoch_publication_for_collection(&collection)?;
        let epoch_write = publication.lock_data_epoch_write()?;
        let generation = self.collection_generation(&collection)?.saturating_add(1);
        let mut tx = self.begin_data_rw_tx(family)?;
        let mut ids = Vec::with_capacity(documents.len());

        for (id, payload) in documents {
            let value_hooks = self.value_hooks();
            Self::validate_document(&schema, &payload, &value_hooks)?;
            let id = id.unwrap_or_else(|| Uuid::new_v4().to_string());
            super::row_id::reject_nul_row_id(&id)?;
            let row_blob = encode_row(&row_schema, &payload)?;
            tx.put(Self::row_key(row_schema.relation_id, &id), row_blob, None)
                .map_err(CassieError::from)?;
            Self::write_document_hash_to_tx(&mut tx, &collection, &id, &row_schema, &payload)?;
            Self::sync_time_series_indexes_for_document(
                &mut tx,
                &id,
                None,
                Some(&payload),
                &indexes,
                generation,
            )?;
            ids.push(id);
        }

        let row_delta = i64::try_from(ids.len()).unwrap_or(i64::MAX);
        let generation = Self::increment_collection_generation_in_tx(&mut tx, &collection)?;
        Self::record_column_batch_maintenance_debt_in_tx(&mut tx, &collection, generation)?;
        Self::record_projection_hash_maintenance_debt_in_tx(&mut tx, &collection, generation)?;
        Self::increment_data_epoch_in_tx(&mut tx)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        drop(epoch_write);
        let _ = self.complete_column_batch_maintenance(&collection, generation, None);
        let _ = self.complete_projection_hash_maintenance(&collection, generation, row_delta);
        Ok(ids)
    }

    pub(crate) fn sync_time_series_indexes_for_document(
        tx: &mut crate::adapter::AdapterTransaction,
        id: &str,
        old_payload: Option<&serde_json::Value>,
        new_payload: Option<&serde_json::Value>,
        indexes: &[IndexMeta],
        generation: u64,
    ) -> Result<(usize, usize), CassieError> {
        let mut deletes = 0usize;
        let mut puts = 0usize;

        for index in indexes {
            let Some(manifest) =
                Self::maintained_time_series_manifest_in_tx(tx, index, generation)?
            else {
                continue;
            };
            let old_entry = match old_payload {
                Some(payload) => Self::time_series_index_entry(index, id, payload)?,
                None => None,
            };
            let new_entry = match new_payload {
                Some(payload) => Self::time_series_index_entry(index, id, payload)?,
                None => None,
            };

            match (old_entry.as_ref(), new_entry.as_ref()) {
                (Some(old), Some(new)) if old.key == new.key => {}
                _ => {
                    if let Some(old) = old_entry.as_ref() {
                        tx.delete(old.key.clone()).map_err(CassieError::from)?;
                        deletes += 1;
                    }
                    if let Some(new) = new_entry.as_ref() {
                        tx.put(new.key.clone(), Vec::new(), None)
                            .map_err(CassieError::from)?;
                        puts += 1;
                    }
                }
            }
            Self::update_time_series_metadata_in_tx(
                tx,
                index,
                manifest,
                old_entry.as_ref(),
                new_entry.as_ref(),
                generation,
            )?;
        }

        check_document_write_failure_point(DocumentWriteFailurePoint::TimeSeriesIndex)?;

        Ok((deletes, puts))
    }

    fn update_time_series_metadata_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        index: &IndexMeta,
        (manifest_key, mut manifest): (Vec<u8>, TimeSeriesManifest),
        old_entry: Option<&TimeSeriesIndexEntry>,
        new_entry: Option<&TimeSeriesIndexEntry>,
        generation: u64,
    ) -> Result<(), CassieError> {
        let (relation_id, index_id) = Self::time_series_storage_ids(index)?;

        if old_entry.map(|entry| &entry.key) != new_entry.map(|entry| &entry.key) {
            if let Some(old) = old_entry {
                Self::adjust_time_series_bucket_count_in_tx(
                    tx,
                    relation_id,
                    index_id,
                    &old.bucket,
                    -1,
                )?;
                manifest.total_membership =
                    manifest.total_membership.checked_sub(1).ok_or_else(|| {
                        CassieError::Parse("time-series manifest membership underflow".to_string())
                    })?;
            }
            if let Some(new) = new_entry {
                Self::adjust_time_series_bucket_count_in_tx(
                    tx,
                    relation_id,
                    index_id,
                    &new.bucket,
                    1,
                )?;
                manifest.total_membership =
                    manifest.total_membership.checked_add(1).ok_or_else(|| {
                        CassieError::ResourceLimit(
                            "time-series manifest membership overflow".to_string(),
                        )
                    })?;
            }
        }
        manifest.generation = generation;
        tx.put(manifest_key, metadata::encode_manifest(&manifest)?, None)
            .map_err(CassieError::from)
    }

    fn adjust_time_series_bucket_count_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        relation_id: u64,
        index_id: u64,
        bucket: &BucketIdentity,
        delta: i8,
    ) -> Result<(), CassieError> {
        let key = key_encoding::time_series_index_bucket_count_key(
            relation_id,
            index_id,
            &bucket.partition,
            bucket.start_seconds,
        );
        let current = tx
            .get(&key)
            .map_err(CassieError::from)?
            .map_or(Ok(0), |raw| metadata::decode_count(&raw))?;
        let next = match delta {
            -1 => current.checked_sub(1).ok_or_else(|| {
                CassieError::Parse("time-series bucket count underflow".to_string())
            })?,
            1 => current.checked_add(1).ok_or_else(|| {
                CassieError::ResourceLimit("time-series bucket count overflow".to_string())
            })?,
            _ => {
                return Err(CassieError::Execution(
                    "invalid time-series bucket count delta".to_string(),
                ));
            }
        };
        if next == 0 {
            tx.delete(key).map_err(CassieError::from)
        } else {
            tx.put(key, metadata::encode_count(next).to_vec(), None)
                .map_err(CassieError::from)
        }
    }

    ///
    /// # Errors
    /// Returns an error when index data cannot be read, refreshed, or published.
    pub fn rebuild_time_series_indexes_for_collection(
        &self,
        collection: &str,
    ) -> Result<(), CassieError> {
        let _source = super::commit_source::CommitSourceScope::enter(
            super::commit_source::CommitSource::TimeSeriesMaintenance,
        );
        for index in self.list_indexes()?.into_iter().filter(|index| {
            index.collection == collection && Self::time_series_index_supports_storage(index)
        }) {
            self.rebuild_time_series_index_for_index(&index)?;
        }
        Ok(())
    }

    pub(crate) fn rebuild_time_series_index_for_index(
        &self,
        index: &IndexMeta,
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(&index.collection);
        let write_gate = self.collection_write_gate(&collection);
        let _write_guard = write_gate.lock();
        if self.get_index(&collection, &index.name)?.as_ref() != Some(index) {
            return Ok(());
        }
        self.rebuild_prepared_time_series_index_for_index(index)
    }

    // The caller holds the collection gate and owns either the installed
    // definition or a durable prepared publication for this index.
    pub(super) fn rebuild_prepared_time_series_index_for_index(
        &self,
        index: &IndexMeta,
    ) -> Result<(), CassieError> {
        if !Self::time_series_index_supports_storage(index) {
            return self.delete_time_series_index_data(&index.collection, &index.name);
        }
        let (relation_id, index_id) = Self::time_series_storage_ids(index)?;
        let prefix = key_encoding::time_series_index_artifact_prefix(relation_id, index_id);
        let mut counts = BucketCounts::new();
        if self.get_index(&index.collection, &index.name)?.is_some() {
            // Queries use this index: they must not see a part of it.
            let mut tx = self.begin_data_rw_tx_for(&index.collection)?;
            Self::delete_keys_with_prefix(&mut tx, prefix)?;
            self.visit_rows_for_build(&index.collection, |rows| {
                for key in entry_keys(index, rows, &mut counts)? {
                    tx.put(key, Vec::new(), None).map_err(CassieError::from)?;
                }
                Ok(())
            })?;
            self.put_bucket_counts_in_tx(&mut tx, index, &counts)?;
            return tx
                .commit(self.write_options_buffered())
                .map_err(CassieError::from);
        }
        self.delete_data_keys_with_prefix_in_batches(&index.collection, &prefix)?;
        let mut batches = 0_usize;
        self.visit_rows_for_build(&index.collection, |rows| {
            let keys = entry_keys(index, rows, &mut counts)?;
            self.commit_index_build_batch(&index.collection, |tx| {
                keys.iter().try_for_each(|key| {
                    tx.put(key.clone(), Vec::new(), None)
                        .map_err(CassieError::from)
                })
            })?;
            batches += 1;
            if batches.is_multiple_of(BUILD_FLUSH_INTERVAL_BATCHES) {
                self.flush_index_build(&index.collection)?;
            }
            Ok(())
        })?;
        self.commit_index_build_batch(&index.collection, |tx| {
            self.put_bucket_counts_in_tx(tx, index, &counts)
        })
    }

    /// Writes the bucket counts of a complete build and the manifest that makes
    /// the index usable.
    fn put_bucket_counts_in_tx(
        &self,
        tx: &mut crate::adapter::AdapterTransaction,
        index: &IndexMeta,
        counts: &BucketCounts,
    ) -> Result<(), CassieError> {
        let (relation_id, index_id) = Self::time_series_storage_ids(index)?;
        let mut total_membership = 0_u64;
        for (bucket, count) in counts {
            total_membership = total_membership.checked_add(*count).ok_or_else(|| {
                CassieError::ResourceLimit("time-series membership count overflow".to_string())
            })?;
            tx.put(
                key_encoding::time_series_index_bucket_count_key(
                    relation_id,
                    index_id,
                    &bucket.partition,
                    bucket.start_seconds,
                ),
                metadata::encode_count(*count).to_vec(),
                None,
            )
            .map_err(CassieError::from)?;
        }
        tx.put(
            key_encoding::time_series_index_manifest_key(relation_id, index_id),
            metadata::encode_manifest(&TimeSeriesManifest {
                version: metadata::FORMAT_VERSION,
                generation: self.collection_generation(&index.collection)?,
                total_membership,
            })?,
            None,
        )
        .map_err(CassieError::from)
    }

    pub(crate) fn delete_time_series_index_data(
        &self,
        collection: &str,
        index_name: &str,
    ) -> Result<(), CassieError> {
        let Some(index) = self.get_index(collection, index_name)? else {
            return Ok(());
        };
        let (relation_id, index_id) = Self::time_series_storage_ids(&index)?;
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        Self::delete_keys_with_prefix(
            &mut tx,
            key_encoding::time_series_index_artifact_prefix(relation_id, index_id),
        )?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(())
    }

    fn time_series_index_supports_storage(index: &IndexMeta) -> bool {
        index.kind == IndexKind::TimeSeries
            && index.normalized_fields().len() == 1
            && bucket_width_duration(index).is_some()
    }

    fn resolved_time_series_index(&self, index: &IndexMeta) -> Result<IndexMeta, CassieError> {
        let mut resolved = index.clone();
        resolved.collection = self.canonical_collection_name(&resolved.collection);
        if resolved.storage_id().is_none() || resolved.relation_id().is_none() {
            let stored = self
                .get_index(&resolved.collection, &resolved.name)?
                .ok_or_else(|| {
                    CassieError::Parse(format!("index '{}' not found", resolved.name))
                })?;
            resolved.set_storage_ids(
                stored.relation_id().ok_or_else(|| {
                    CassieError::Parse(format!(
                        "index '{}' is missing its relation id",
                        resolved.name
                    ))
                })?,
                stored.storage_id().ok_or_else(|| {
                    CassieError::Parse(format!(
                        "index '{}' is missing its storage id",
                        resolved.name
                    ))
                })?,
            );
        }
        Ok(resolved)
    }

    fn time_series_storage_ids(index: &IndexMeta) -> Result<(u64, u64), CassieError> {
        let relation_id = index.relation_id().ok_or_else(|| {
            CassieError::Parse(format!("index '{}' is missing its relation id", index.name))
        })?;
        let index_id = index.storage_id().ok_or_else(|| {
            CassieError::Parse(format!("index '{}' is missing its storage id", index.name))
        })?;
        Ok((relation_id, index_id))
    }

    fn time_series_index_entry(
        index: &IndexMeta,
        id: &str,
        payload: &serde_json::Value,
    ) -> Result<Option<TimeSeriesIndexEntry>, CassieError> {
        if !Self::time_series_index_supports_storage(index) {
            return Ok(None);
        }
        let timestamp_field = time_series_timestamp_field(index);
        let Some(timestamp) =
            payload_field(payload, timestamp_field).and_then(|value| value.as_str())
        else {
            return Ok(None);
        };
        let Some(width) = bucket_width_duration(index) else {
            return Ok(None);
        };
        let Some((seconds, nanos)) = timestamp_instant(timestamp) else {
            return Ok(None);
        };
        let partition = partition_key(index, payload);
        let bucket_start_seconds = time_series_bucket_start(seconds, width.whole_seconds());
        let key = key_encoding::time_series_index_entry_key(
            index.relation_id().ok_or_else(|| {
                CassieError::Parse(format!("index '{}' is missing its relation id", index.name))
            })?,
            index.storage_id().ok_or_else(|| {
                CassieError::Parse(format!("index '{}' is missing its storage id", index.name))
            })?,
            &partition,
            bucket_start_seconds,
            seconds,
            nanos,
            id,
        );
        Ok(Some(TimeSeriesIndexEntry {
            key,
            bucket: BucketIdentity {
                partition,
                start_seconds: bucket_start_seconds,
            },
        }))
    }
}

/// The start of the bucket of `width_seconds` that holds `seconds`. The
/// infinities are buckets of their own at the ends of the range.
fn time_series_bucket_start(seconds: i64, width_seconds: i64) -> i64 {
    match seconds {
        i64::MIN | i64::MAX => seconds,
        _ => seconds
            .div_euclid(width_seconds)
            .saturating_mul(width_seconds),
    }
}

fn bucket_width_duration(index: &IndexMeta) -> Option<TimeDuration> {
    let raw = index.options.get("bucket_width")?.trim();
    let mut parts = raw.split_whitespace();
    let amount = parts.next()?.parse::<i64>().ok()?;
    let unit = parts.next()?.to_ascii_lowercase();
    if amount <= 0 || parts.next().is_some() {
        return None;
    }
    match unit.as_str() {
        "minute" | "minutes" => Some(TimeDuration::minutes(amount)),
        "hour" | "hours" => Some(TimeDuration::hours(amount)),
        "day" | "days" => Some(TimeDuration::days(amount)),
        _ => None,
    }
}

fn time_series_timestamp_field(index: &IndexMeta) -> &str {
    index.fields.first().unwrap_or(&index.field)
}

fn partition_fields(index: &IndexMeta) -> impl Iterator<Item = &str> {
    index
        .options
        .get("partition_by")
        .map_or("", String::as_str)
        .split(',')
        .map(str::trim)
        .filter(|field| !field.is_empty())
}

fn partition_key(index: &IndexMeta, payload: &serde_json::Value) -> String {
    let values = partition_fields(index)
        .map(|field| {
            payload_field(payload, field).map_or_else(|| "null".to_string(), partition_value)
        })
        .collect::<Vec<_>>();
    if values.is_empty() {
        "none".to_string()
    } else {
        values.join("\u{1f}")
    }
}

fn partition_value(value: &serde_json::Value) -> String {
    if let Some(value) = value.as_str() {
        return value.to_string();
    }
    if value.is_null() {
        return "null".to_string();
    }
    value.to_string()
}

fn payload_field<'a>(payload: &'a serde_json::Value, field: &str) -> Option<&'a serde_json::Value> {
    payload.as_object().and_then(|object| object.get(field))
}
