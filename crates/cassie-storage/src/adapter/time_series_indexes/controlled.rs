use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;
use std::ops::ControlFlow;

use cntryl_midge::Query;

use super::{
    key_encoding, metadata, time_series_scan_query, BucketIdentity, CassieError, IndexMeta, Midge,
    TimeSeriesIndexScanHit, CORRUPT_BUCKET_METADATA, DANGLING_BUCKET_MEMBERSHIP,
    INCOMPLETE_BUCKET_MEMBERSHIP, MISSING_BUCKET_METADATA, STALE_BUCKET_METADATA,
};
use crate::adapter::column_store::validation as column_validation;
use crate::adapter::{DocumentRef, QueryMemoryReservation, StorageRequestContext};

#[path = "controlled/rollup_snapshot.rs"]
mod rollup_snapshot;
pub use rollup_snapshot::RollupSourceRead;

/// Each page is a scan of its own, which opens every file of the range again.
pub(super) const CONTROLLED_PAGE_ENTRIES: usize = 4096;
/// The most buckets whose counts are looked up instead of scanned.
const MAX_COUNT_LOOKUPS: usize = 32;
/// How many times its length a short read may grow to end a group of equal
/// timestamps.
const LONGEST_GROUP_FACTOR: usize = 2;

#[derive(Debug)]
#[doc(hidden)]
pub struct ControlledTimeSeriesIndexScanReport {
    pub hits: Vec<TimeSeriesIndexScanHit>,
    pub entries_scanned: usize,
    /// Whether the read reached the end of the bounds. The counts of the buckets
    /// are compared only then.
    pub is_complete: bool,
    /// Buckets outside the bounds, as far as the read met them.
    pub buckets_left_out: usize,
    pub generation: u64,
    pub memory: Vec<QueryMemoryReservation>,
}

#[derive(Debug)]
pub enum ControlledTimeSeriesIndexScanOutcome {
    Native(ControlledTimeSeriesIndexScanReport),
    Fallback(&'static str),
}

#[derive(Debug)]
#[doc(hidden)]
pub struct ControlledTimeSeriesDocumentScanReport {
    pub documents: Vec<DocumentRef>,
    pub memory: QueryMemoryReservation,
}

#[derive(Debug)]
pub enum ControlledTimeSeriesDocumentScanOutcome {
    Native(ControlledTimeSeriesDocumentScanReport),
    Fallback(&'static str),
}

pub(super) struct ControlledIntegrity {
    generation: u64,
    pub(super) manifest_total: u64,
    pub(super) expected_total: u64,
    pub(super) expected_counts: BTreeMap<BucketIdentity, u64>,
    /// Whether `expected_counts` has every bucket of the index.
    is_complete: bool,
    buckets_left_out: usize,
    pub(super) memory: QueryMemoryReservation,
}

struct ControlledIndexRequest<'a> {
    index: &'a IndexMeta,
    relation_id: u64,
    index_id: u64,
    partitions: &'a [Option<&'a str>],
    lower_bucket_seconds: Option<i64>,
    upper_bucket_seconds: Option<i64>,
    max_entries: Option<usize>,
}

struct ControlledHits {
    hits: Vec<TimeSeriesIndexScanHit>,
    is_complete: bool,
    observed_counts: BTreeMap<BucketIdentity, u64>,
    memory: QueryMemoryReservation,
}

pub(super) enum ControlledIntegrityOutcome {
    Valid(ControlledIntegrity),
    Fallback(&'static str),
}

impl Midge {
    /// The entries of an index within the bounds, in time order for one
    /// partition. With `max_entries` a read of one partition may stop after that
    /// many, at the end of a group of equal timestamps.
    ///
    /// # Errors
    /// Returns request-control, range validation, or index read errors.
    pub fn scan_time_series_index_controlled(
        &self,
        index: &IndexMeta,
        partition_key: Option<&str>,
        lower_bucket_seconds: Option<i64>,
        upper_bucket_seconds: Option<i64>,
        max_entries: Option<usize>,
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledTimeSeriesIndexScanOutcome, CassieError> {
        let index = self.resolved_time_series_index(index)?;
        if !Self::time_series_index_supports_storage(&index) {
            return Err(CassieError::Unsupported(format!(
                "time-series index '{}' has unsupported bucket storage options",
                index.name
            )));
        }
        let tx = self.begin_data_readonly_tx_for(&index.collection)?;
        self.scan_controlled_time_series_in(
            &tx,
            &index,
            partition_key,
            (lower_bucket_seconds, upper_bucket_seconds),
            max_entries,
            controls,
        )
    }

    fn scan_controlled_time_series_in(
        &self,
        tx: &crate::adapter::AdapterTransaction,
        index: &IndexMeta,
        partition_key: Option<&str>,
        bounds: BucketBounds,
        max_entries: Option<usize>,
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledTimeSeriesIndexScanOutcome, CassieError> {
        let (relation_id, index_id) = Self::time_series_storage_ids(index)?;
        let integrity = match self.load_controlled_integrity(
            tx,
            index,
            (relation_id, index_id),
            (partition_key, bounds),
            controls,
        )? {
            ControlledIntegrityOutcome::Valid(integrity) => integrity,
            ControlledIntegrityOutcome::Fallback(reason) => {
                return Ok(ControlledTimeSeriesIndexScanOutcome::Fallback(reason));
            }
        };
        let partitions = partitions_to_read(&integrity, partition_key, bounds);
        let request = ControlledIndexRequest {
            index,
            relation_id,
            index_id,
            partitions: &partitions,
            lower_bucket_seconds: bounds.0,
            upper_bucket_seconds: bounds.1,
            max_entries: max_entries.filter(|max| {
                reads_one_partition(&integrity, &partitions)
                    && is_short_read(&integrity, *max, partition_key, bounds)
            }),
        };
        let decoded = load_controlled_hits(self, tx, &request, controls)?;
        let counts_match = if decoded.is_complete {
            requested_counts_match(&integrity, &decoded.observed_counts, partition_key, bounds)
        } else {
            decoded.observed_counts.iter().all(|(bucket, observed)| {
                integrity
                    .expected_counts
                    .get(bucket)
                    .is_none_or(|expected| observed <= expected)
            })
        };
        if !counts_match {
            return Ok(ControlledTimeSeriesIndexScanOutcome::Fallback(
                INCOMPLETE_BUCKET_MEMBERSHIP,
            ));
        }
        if decoded
            .observed_counts
            .keys()
            .any(|bucket| !integrity.expected_counts.contains_key(bucket))
        {
            return Ok(ControlledTimeSeriesIndexScanOutcome::Fallback(
                MISSING_BUCKET_METADATA,
            ));
        }
        if integrity.is_complete && integrity.expected_total != integrity.manifest_total {
            return Ok(ControlledTimeSeriesIndexScanOutcome::Fallback(
                CORRUPT_BUCKET_METADATA,
            ));
        }
        let entries_scanned = decoded.hits.len();
        Ok(ControlledTimeSeriesIndexScanOutcome::Native(
            ControlledTimeSeriesIndexScanReport {
                hits: decoded.hits,
                entries_scanned,
                is_complete: decoded.is_complete,
                buckets_left_out: integrity.buckets_left_out,
                generation: integrity.generation,
                memory: vec![integrity.memory, decoded.memory],
            },
        ))
    }

    /// The manifest of an index and the counts of the buckets that a read of
    /// `selected` needs. The total of the manifest can only be compared when
    /// that is every bucket.
    pub(super) fn load_controlled_integrity(
        &self,
        tx: &crate::adapter::AdapterTransaction,
        index: &IndexMeta,
        (relation_id, index_id): (u64, u64),
        selected: (Option<&str>, BucketBounds),
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledIntegrityOutcome, CassieError> {
        check_controls(controls)?;
        let mut memory = controls.reserve_query_memory(0)?;
        let manifest_key = key_encoding::time_series_index_manifest_key(relation_id, index_id);
        let manifest_raw = tx.get(&manifest_key).map_err(CassieError::from)?;
        check_controlled_entry(self, controls)?;
        let Some(manifest_raw) = manifest_raw else {
            return Ok(ControlledIntegrityOutcome::Fallback(
                MISSING_BUCKET_METADATA,
            ));
        };
        memory.try_grow(manifest_key.len().saturating_add(manifest_raw.len()))?;
        let Ok(manifest) = metadata::decode_manifest(&manifest_raw) else {
            return Ok(ControlledIntegrityOutcome::Fallback(
                CORRUPT_BUCKET_METADATA,
            ));
        };
        if manifest.version != metadata::FORMAT_VERSION {
            return Ok(ControlledIntegrityOutcome::Fallback(
                CORRUPT_BUCKET_METADATA,
            ));
        }
        let generation = Self::load_collection_generation_from_tx(tx, &index.collection)?;
        if manifest.generation != generation {
            return Ok(ControlledIntegrityOutcome::Fallback(STALE_BUCKET_METADATA));
        }
        let count_prefix =
            key_encoding::time_series_index_bucket_count_prefix(relation_id, index_id);
        let mut expected_counts = BTreeMap::new();
        let mut expected_total = 0u64;
        let is_complete = selected == (None, (None, None));
        let buckets_left_out = read_bucket_counts(
            (self, tx, controls),
            index,
            (relation_id, index_id),
            selected,
            |key, raw| {
                memory.try_grow(
                    key.len()
                        .saturating_add(raw.len())
                        .saturating_add(size_of::<BucketIdentity>()),
                )?;
                let Some((partition, start_seconds)) =
                    key_encoding::decode_time_series_bucket_count_key(key, &count_prefix)
                else {
                    return Err(CassieError::Parse(
                        "invalid time-series bucket count key".to_string(),
                    ));
                };
                let count = metadata::decode_count(raw)?;
                if count == 0
                    || expected_counts
                        .insert(
                            BucketIdentity {
                                partition,
                                start_seconds,
                            },
                            count,
                        )
                        .is_some()
                {
                    return Err(CassieError::Parse(
                        "corrupt time-series bucket counts".to_string(),
                    ));
                }
                expected_total = expected_total.checked_add(count).ok_or_else(|| {
                    CassieError::Parse("time-series membership count overflow".to_string())
                })?;
                Ok(())
            },
        )?;
        Ok(ControlledIntegrityOutcome::Valid(ControlledIntegrity {
            generation,
            manifest_total: manifest.total_membership,
            expected_total,
            expected_counts,
            is_complete,
            buckets_left_out,
            memory,
        }))
    }

    ///
    /// # Errors
    /// Returns request-control, index read, or document decoding errors.
    pub fn scan_time_series_hit_documents_controlled(
        &self,
        index: &IndexMeta,
        hits: &[TimeSeriesIndexScanHit],
        fields: &[String],
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledTimeSeriesDocumentScanOutcome, CassieError> {
        let index = self.resolved_time_series_index(index)?;
        let collection = &index.collection;
        let row_schema = self.row_schema(collection)?;
        let column_store = self.collection_uses_column_store(collection)?;
        let tx = self.begin_data_readonly_tx_for(collection)?;
        self.scan_controlled_hit_documents_in(
            &index,
            (&tx, &row_schema, column_store),
            hits,
            fields,
            controls,
        )
    }

    fn scan_controlled_hit_documents_in(
        &self,
        index: &IndexMeta,
        (tx, row_schema, column_store): (
            &crate::adapter::AdapterTransaction,
            &crate::adapter::RowSchema,
            bool,
        ),
        hits: &[TimeSeriesIndexScanHit],
        fields: &[String],
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledTimeSeriesDocumentScanOutcome, CassieError> {
        if column_store {
            return self.scan_column_store_time_series_hits_controlled(
                index,
                (tx, row_schema),
                hits,
                fields,
                controls,
            );
        }
        let projection = fields
            .iter()
            .map(|field| {
                cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(field)
            })
            .collect::<std::collections::HashSet<_>>();
        let mut memory = controls.reserve_query_memory(0)?;
        let mut documents = Vec::new();
        for hit in hits {
            check_controls(controls)?;
            let raw = match tx
                .get(&Self::row_key(row_schema.relation_id, &hit.id))
                .map_err(CassieError::from)?
            {
                Some(raw) => Some(raw),
                None => tx
                    .get(&Self::doc_key(&index.collection, &hit.id))
                    .map_err(CassieError::from)?,
            };
            check_controlled_entry(self, controls)?;
            let Some(raw) = raw else {
                return Ok(ControlledTimeSeriesDocumentScanOutcome::Fallback(
                    DANGLING_BUCKET_MEMBERSHIP,
                ));
            };
            memory.try_grow(
                raw.len()
                    .saturating_mul(3)
                    .saturating_add(hit.id.len())
                    .saturating_add(size_of::<DocumentRef>()),
            )?;
            let full_payload =
                super::super::decode_row_with_hooks(row_schema, &raw, tx.value_hooks())?;
            let Some(expected_entry) =
                Self::time_series_index_entry(index, &hit.id, &full_payload)?
            else {
                return Ok(ControlledTimeSeriesDocumentScanOutcome::Fallback(
                    DANGLING_BUCKET_MEMBERSHIP,
                ));
            };
            if expected_entry.key != hit.entry_key {
                return Ok(ControlledTimeSeriesDocumentScanOutcome::Fallback(
                    DANGLING_BUCKET_MEMBERSHIP,
                ));
            }
            let payload = super::super::decode_projected_row_with_hooks(
                row_schema,
                &raw,
                &projection,
                tx.value_hooks(),
            )?;
            documents.try_reserve_exact(1).map_err(|error| {
                CassieError::ResourceLimit(format!(
                    "unable to retain controlled time-series row: {error}"
                ))
            })?;
            documents.push(DocumentRef {
                id: hit.id.clone(),
                payload,
            });
        }
        Ok(ControlledTimeSeriesDocumentScanOutcome::Native(
            ControlledTimeSeriesDocumentScanReport { documents, memory },
        ))
    }

    fn scan_column_store_time_series_hits_controlled(
        &self,
        index: &IndexMeta,
        (tx, row_schema): (
            &crate::adapter::AdapterTransaction,
            &crate::adapter::RowSchema,
        ),
        hits: &[TimeSeriesIndexScanHit],
        fields: &[String],
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledTimeSeriesDocumentScanOutcome, CassieError> {
        let collection = &index.collection;
        let projection = fields
            .iter()
            .map(|field| {
                cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(field)
            })
            .collect::<std::collections::HashSet<_>>();
        let mut memory = controls.reserve_query_memory(0)?;
        let mut documents = Vec::new();
        for hit in hits {
            check_controls(controls)?;
            let marker_key = Self::column_store_row_key(row_schema.relation_id, &hit.id);
            let marker = tx.get(&marker_key).map_err(CassieError::from)?;
            check_controlled_entry(self, controls)?;
            let Some(marker) = marker else {
                return Ok(ControlledTimeSeriesDocumentScanOutcome::Fallback(
                    DANGLING_BUCKET_MEMBERSHIP,
                ));
            };
            let marker_version = column_validation::decode_marker(collection, &hit.id, &marker)?;
            memory.try_grow(checked_column_candidate_bytes(&[
                marker_key.len(),
                marker.len(),
                hit.id.len(),
                size_of::<DocumentRef>(),
                size_of::<serde_json::Value>(),
            ])?)?;

            let mut payload = serde_json::Map::new();
            for field in row_schema.fields.iter().filter(|field| {
                !field.retired
                    && projection.contains(
                        &cassie_sql::column_identifier::ColumnIdentifierPath::from_field_name(
                            &field.name,
                        )
                        .lookup_key(),
                    )
            }) {
                check_controls(controls)?;
                let field_key =
                    Self::column_store_field_key(row_schema.relation_id, field.field_id, &hit.id);
                let raw = tx.get(&field_key).map_err(CassieError::from)?;
                check_controlled_entry(self, controls)?;
                let Some(raw) = raw else {
                    if column_validation::field_is_required(field, marker_version) {
                        return Err(column_validation::missing_field(collection, &hit.id, field));
                    }
                    continue;
                };
                memory.try_grow(column_candidate_field_bytes(
                    field,
                    field_key.len(),
                    super::super::column_store::column_payload_logical_len(&raw),
                )?)?;
                if let Some(value) = column_validation::decode_field(
                    collection,
                    &hit.id,
                    field,
                    &raw,
                    &self.value_hooks(),
                )? {
                    payload.insert(field.name.clone(), value);
                }
            }

            let payload = serde_json::Value::Object(payload);
            let Some(expected_entry) = Self::time_series_index_entry(index, &hit.id, &payload)?
            else {
                return Ok(ControlledTimeSeriesDocumentScanOutcome::Fallback(
                    DANGLING_BUCKET_MEMBERSHIP,
                ));
            };
            if expected_entry.key != hit.entry_key {
                return Ok(ControlledTimeSeriesDocumentScanOutcome::Fallback(
                    DANGLING_BUCKET_MEMBERSHIP,
                ));
            }
            documents.try_reserve_exact(1).map_err(|error| {
                CassieError::ResourceLimit(format!(
                    "unable to retain controlled time-series row: {error}"
                ))
            })?;
            documents.push(DocumentRef {
                id: hit.id.clone(),
                payload,
            });
        }
        Ok(ControlledTimeSeriesDocumentScanOutcome::Native(
            ControlledTimeSeriesDocumentScanReport { documents, memory },
        ))
    }
}

pub(super) fn column_candidate_field_bytes(
    field: &crate::row_blob::RowFieldMeta,
    key_bytes: usize,
    raw_value_bytes: usize,
) -> Result<usize, CassieError> {
    let decoded_bytes = raw_value_bytes
        .checked_mul(super::super::streaming_scans::decode_expansion_factor(
            &field.data_type,
        ))
        .ok_or_else(|| {
            CassieError::ResourceLimit("time-series column field size overflow".to_string())
        })?;
    checked_column_candidate_bytes(&[
        key_bytes,
        raw_value_bytes,
        cassie_core::request::accounted::json::JSON_MAP_ENTRY_BYTES,
        field.name.len(),
        size_of::<serde_json::Value>(),
        decoded_bytes,
    ])
}

fn checked_column_candidate_bytes(values: &[usize]) -> Result<usize, CassieError> {
    values.iter().try_fold(0usize, |total, value| {
        total.checked_add(*value).ok_or_else(|| {
            CassieError::ResourceLimit("time-series column row size overflow".to_string())
        })
    })
}

/// The first bucket start a read includes and the first it leaves out.
pub(super) type BucketBounds = (Option<i64>, Option<i64>);

fn is_within(bucket: &BucketIdentity, (lower, upper): BucketBounds) -> bool {
    lower.is_none_or(|lower| bucket.start_seconds >= lower)
        && upper.is_none_or(|upper| bucket.start_seconds < upper)
}

/// The partitions to read between the bounds. Entries order by bucket only
/// within one partition, so a bounded read that names none reads each
/// partition that has a bucket there. `None` reads every entry of the index.
fn partitions_to_read<'a>(
    integrity: &'a ControlledIntegrity,
    partition_key: Option<&'a str>,
    bounds: BucketBounds,
) -> Vec<Option<&'a str>> {
    if matches!(bounds, (Some(lower), Some(upper)) if lower >= upper) {
        return Vec::new();
    }
    if partition_key.is_some() {
        return vec![partition_key];
    }
    let expected = &integrity.expected_counts;
    if integrity.is_complete && expected.keys().all(|bucket| is_within(bucket, bounds)) {
        return vec![None];
    }
    let mut partitions = expected
        .keys()
        .filter(|bucket| is_within(bucket, bounds))
        .map(|bucket| Some(bucket.partition.as_str()))
        .collect::<Vec<_>>();
    partitions.dedup();
    partitions
}

/// Whether the entries of `partitions` are in time order.
fn reads_one_partition(integrity: &ControlledIntegrity, partitions: &[Option<&str>]) -> bool {
    match partitions {
        [Some(_)] => true,
        // Every partition of the index, in one scan.
        [None] => {
            let mut buckets = integrity.expected_counts.keys();
            let first = buckets.next().map(|bucket| &bucket.partition);
            buckets.all(|bucket| Some(&bucket.partition) == first)
        }
        _ => false,
    }
}

/// Whether `max_entries` is at most a quarter of the entries within the bounds.
/// A longer read costs too much when the whole range has to be read after it.
fn is_short_read(
    integrity: &ControlledIntegrity,
    max_entries: usize,
    partition_key: Option<&str>,
    bounds: BucketBounds,
) -> bool {
    let entries = integrity
        .expected_counts
        .iter()
        .filter(|(bucket, _)| {
            partition_key.is_none_or(|partition| partition == bucket.partition)
                && is_within(bucket, bounds)
        })
        .fold(0_u64, |total, (_, count)| total.saturating_add(*count));
    u64::try_from(max_entries).is_ok_and(|max| max.saturating_mul(4) <= entries)
}

/// The starts of the buckets within finite bounds, unless they are too many to
/// look up one by one. A lookup keeps the files that it opens; a scan does not.
fn few_buckets(index: &IndexMeta, bounds: BucketBounds) -> Option<Vec<i64>> {
    let (lower, upper) = (bounds.0?, bounds.1?);
    let width = super::bucket_width_duration(index)?.whole_seconds();
    if matches!((lower, upper), (i64::MIN, _) | (_, i64::MAX)) {
        return None;
    }
    let first = match super::time_series_bucket_start(lower, width) {
        start if start < lower => start.checked_add(width)?,
        start => start,
    };
    let starts = std::iter::successors(Some(first), |start| start.checked_add(width))
        .take_while(|start| *start < upper)
        .take(MAX_COUNT_LOOKUPS + 1)
        .collect::<Vec<_>>();
    (starts.len() <= MAX_COUNT_LOOKUPS).then_some(starts)
}

type CountVisitor<'a> = &'a mut dyn FnMut(&[u8], &[u8]) -> Result<(), CassieError>;

/// Visits the count records of the buckets that `selected` names by partition
/// and bounds, and returns how many others it met. Records order by partition
/// and then by bucket, so a read with bounds and without a partition goes from
/// one partition to the next.
fn read_bucket_counts(
    (midge, tx, controls): (
        &Midge,
        &crate::adapter::AdapterTransaction,
        &StorageRequestContext<'_>,
    ),
    index: &IndexMeta,
    (relation_id, index_id): (u64, u64),
    (partition, bounds): (Option<&str>, BucketBounds),
    mut visit: impl FnMut(&[u8], &[u8]) -> Result<(), CassieError>,
) -> Result<usize, CassieError> {
    if matches!(bounds, (Some(lower), Some(upper)) if lower >= upper) {
        return Ok(0);
    }
    let all = key_encoding::time_series_index_bucket_count_prefix(relation_id, index_id);
    let all_end = cntryl_lexkey::LexKey::prefix_end(&all);
    let key_of = |partition: &str, bucket| {
        key_encoding::time_series_index_bucket_count_key(relation_id, index_id, partition, bucket)
    };
    let query = |start: Vec<u8>, end: Vec<u8>| {
        Query::new()
            .prefix(all.clone().into())
            .start_key(start.into())
            .end_key(end.into())
    };
    let read = |start: Vec<u8>, end: Vec<u8>, visit: CountVisitor<'_>| {
        controlled_scan_pages(
            midge,
            tx,
            controls,
            |next| {
                query(next.unwrap_or_else(|| start.clone()), end.clone())
                    .limit(CONTROLLED_PAGE_ENTRIES)
            },
            |key, value| visit(key, value).map(ControlFlow::Continue),
        )
        .map(|_| ())
    };
    // `infinity` is in the bucket of the last second.
    let end_of = |partition: &str| {
        let mut end = key_of(partition, i64::MAX);
        end.push(0);
        end
    };
    let range_in = |partition: &str| {
        let lower = key_of(partition, bounds.0.unwrap_or(i64::MIN));
        let upper = bounds
            .1
            .map_or_else(|| end_of(partition), |upper| key_of(partition, upper));
        (lower, upper)
    };
    if let Some(partition) = partition {
        if let Some(buckets) = few_buckets(index, bounds) {
            for bucket in buckets {
                let key = key_of(partition, bucket);
                let count = tx.get(&key).map_err(CassieError::from)?;
                check_controlled_entry(midge, controls)?;
                if let Some(count) = count {
                    visit(&key, &count)?;
                }
            }
            return Ok(0);
        }
        let (start, end) = range_in(partition);
        return read(start, end, &mut visit).map(|()| 0);
    }
    if bounds == (None, None) {
        return read(all.clone(), all_end, &mut visit).map(|()| 0);
    }
    let mut left_out = 0;
    let mut from = all.clone();
    loop {
        check_controls(controls)?;
        let next = tx
            .scan(&query(from, all_end.clone()).limit(1))
            .map_err(CassieError::from)?
            .next()
            .transpose()
            .map_err(CassieError::from)?;
        let Some((key, value)) = next else {
            return Ok(left_out);
        };
        check_controlled_entry(midge, controls)?;
        let (partition, _) = key_encoding::decode_time_series_bucket_count_key(&key, &all)
            .ok_or_else(|| {
                CassieError::Parse("invalid time-series bucket count key".to_string())
            })?;
        let (mut start, end) = range_in(&partition);
        if (start.as_slice()..end.as_slice()).contains(&key.as_ref()) {
            visit(&key, &value)?;
            start = key.to_vec();
            start.push(0);
        } else {
            left_out += 1;
        }
        if key.as_ref() < end.as_slice() {
            read(start, end, &mut visit)?;
        }
        from = end_of(&partition);
    }
}

fn requested_counts_match(
    integrity: &ControlledIntegrity,
    observed_counts: &BTreeMap<BucketIdentity, u64>,
    partition_key: Option<&str>,
    bounds: BucketBounds,
) -> bool {
    for (bucket, expected) in integrity.expected_counts.iter().filter(|(bucket, _)| {
        partition_key.is_none_or(|partition| partition == bucket.partition)
            && is_within(bucket, bounds)
    }) {
        if observed_counts.get(bucket).copied().unwrap_or_default() != *expected {
            return false;
        }
    }
    true
}

fn load_controlled_hits(
    midge: &Midge,
    tx: &crate::adapter::AdapterTransaction,
    request: &ControlledIndexRequest<'_>,
    controls: &StorageRequestContext<'_>,
) -> Result<ControlledHits, CassieError> {
    let data_prefix = Midge::time_series_index_data_prefix(request.relation_id, request.index_id);
    let mut memory = controls.reserve_query_memory(0)?;
    let mut seen_ids = BTreeSet::new();
    let mut observed_counts = BTreeMap::<BucketIdentity, u64>::new();
    let mut hits = Vec::<TimeSeriesIndexScanHit>::new();
    let mut is_complete = true;
    for partition in request.partitions {
        let scanned = controlled_scan_pages(
            midge,
            tx,
            controls,
            |start_key| controlled_hit_query(request, *partition, start_key),
            |key, raw| {
                let retained = key
                    .len()
                    .checked_mul(2)
                    .and_then(|bytes| bytes.checked_add(size_of::<TimeSeriesIndexScanHit>()))
                    .ok_or_else(|| {
                        CassieError::ResourceLimit("time-series hit size overflow".to_string())
                    })?;
                memory.try_grow(retained)?;
                let decoded = super::decode_time_series_hits(
                    vec![(key.to_vec(), raw.to_vec())],
                    &data_prefix,
                    &request.index.name,
                )?;
                let hit = decoded.hits.into_iter().next().ok_or_else(|| {
                    CassieError::Parse("missing decoded time-series hit".to_string())
                })?;
                // Past a long group of equal timestamps the read goes on to the end
                // of the range, so that a caller never repeats most of it.
                if request.max_entries.is_some_and(|max| {
                    (max..=max.saturating_mul(LONGEST_GROUP_FACTOR)).contains(&hits.len())
                }) && hits.last().is_some_and(|last| last.instant != hit.instant)
                {
                    return Ok(ControlFlow::Break(()));
                }
                if !seen_ids.insert(hit.id.clone()) {
                    return Err(CassieError::Parse(
                        "duplicate time-series membership id".to_string(),
                    ));
                }
                for (bucket, count) in decoded.observed_counts {
                    let observed = observed_counts.entry(bucket).or_default();
                    *observed = observed.saturating_add(count);
                }
                hits.try_reserve_exact(1).map_err(|error| {
                    CassieError::ResourceLimit(format!(
                        "unable to retain controlled time-series hit: {error}"
                    ))
                })?;
                hits.push(hit);
                Ok(ControlFlow::Continue(()))
            },
        )?;
        is_complete &= scanned.is_continue();
    }
    Ok(ControlledHits {
        hits,
        is_complete,
        observed_counts,
        memory,
    })
}

fn controlled_hit_query(
    request: &ControlledIndexRequest<'_>,
    partition_key: Option<&str>,
    start_key: Option<Vec<u8>>,
) -> Query {
    let mut query = time_series_scan_query(
        request.relation_id,
        request.index_id,
        partition_key,
        request.lower_bucket_seconds,
        request.upper_bucket_seconds,
    )
    .limit(CONTROLLED_PAGE_ENTRIES);
    if let Some(start_key) = start_key {
        query = query.start_key(start_key.into());
    }
    query
}

/// Visits the entries page by page until they end or `visit` breaks off.
fn controlled_scan_pages(
    midge: &Midge,
    tx: &crate::adapter::AdapterTransaction,
    controls: &StorageRequestContext<'_>,
    mut query_for_page: impl FnMut(Option<Vec<u8>>) -> Query,
    mut visit: impl FnMut(&[u8], &[u8]) -> Result<ControlFlow<()>, CassieError>,
) -> Result<ControlFlow<()>, CassieError> {
    let mut next_key = None;
    loop {
        check_controls(controls)?;
        let query = query_for_page(next_key.take());
        midge.record_query_scan_opened();
        let scan = tx.scan(&query).map_err(CassieError::from)?;
        let mut entries = 0usize;
        let mut last_key = None;
        for entry in scan {
            check_controls(controls)?;
            let (key, value) = entry.map_err(CassieError::from)?;
            check_controlled_entry(midge, controls)?;
            entries = entries.saturating_add(1);
            last_key = Some(key.to_vec());
            if visit(&key, &value)?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        if entries < CONTROLLED_PAGE_ENTRIES {
            return Ok(ControlFlow::Continue(()));
        }
        let mut start = last_key.ok_or_else(|| {
            CassieError::Execution("controlled time-series page lost its cursor".to_string())
        })?;
        start.push(0);
        next_key = Some(start);
    }
}

pub(super) fn check_controls(controls: &StorageRequestContext<'_>) -> Result<(), CassieError> {
    if controls.is_canceled() {
        return Err(CassieError::QueryCanceled);
    }
    if controls.is_timed_out() {
        return Err(CassieError::DeadlineExceeded);
    }
    Ok(())
}

pub(super) fn check_controlled_entry(
    midge: &Midge,
    controls: &StorageRequestContext<'_>,
) -> Result<(), CassieError> {
    check_controls(controls)?;
    midge.record_query_scan_entry();
    if super::super::should_cancel_controlled_query_scan(controls) {
        return Err(CassieError::QueryCanceled);
    }
    Ok(())
}
