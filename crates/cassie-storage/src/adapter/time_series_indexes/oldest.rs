use std::collections::BTreeMap;
use std::mem::size_of;

use super::controlled::{
    check_controlled_entry, check_controls, ControlledIntegrityOutcome, CONTROLLED_PAGE_ENTRIES,
};
use super::{
    decode_time_series_hits, time_series_scan_query, BucketIdentity, CassieError, IndexMeta, Midge,
    CORRUPT_BUCKET_METADATA, INCOMPLETE_BUCKET_MEMBERSHIP,
};
use crate::adapter::{AdapterTransaction, QueryMemoryReservation, StorageRequestContext};

/// Rows with a timestamp before a requested instant.
#[derive(Debug)]
pub struct OldestTimeSeriesEntries {
    /// Row ids in the order of the index: by partition, then by time.
    pub ids: Vec<String>,
    pub memory: QueryMemoryReservation,
}

#[derive(Debug)]
pub enum OldestTimeSeriesEntriesOutcome {
    Native(OldestTimeSeriesEntries),
    /// The index is not current. The reason names what is wrong with it.
    Fallback(&'static str),
}

struct OldestEntriesRequest<'a> {
    tx: &'a AdapterTransaction,
    index: &'a IndexMeta,
    before: (i64, u32),
    limit: usize,
    controls: &'a StorageRequestContext<'a>,
}

/// What one partition holds before the instant.
struct PartitionEntries {
    counts: BTreeMap<BucketIdentity, u64>,
    /// The bucket in which reading stopped, which may hold more entries.
    stopped_in: Option<i64>,
}

impl Midge {
    /// The first `limit` rows of a time-series index whose timestamp lies
    /// before `before`, given as seconds and nanoseconds since the Unix epoch.
    /// Reads no more than one later entry per partition.
    ///
    /// # Errors
    /// Returns request-control, memory limit, or index read errors.
    pub fn oldest_time_series_entries(
        &self,
        index: &IndexMeta,
        before: (i64, u32),
        limit: usize,
        controls: &StorageRequestContext<'_>,
    ) -> Result<OldestTimeSeriesEntriesOutcome, CassieError> {
        let index = self.resolved_time_series_index(index)?;
        if !Self::time_series_index_supports_storage(&index) {
            return Err(CassieError::Unsupported(format!(
                "time-series index '{}' has unsupported bucket storage options",
                index.name
            )));
        }
        let tx = self.begin_data_readonly_tx_for(&index.collection)?;
        let (relation_id, index_id) = Self::time_series_storage_ids(&index)?;
        let integrity = match self.load_controlled_integrity(
            &tx,
            &index.collection,
            relation_id,
            index_id,
            (None, (None, None)),
            controls,
        )? {
            ControlledIntegrityOutcome::Valid(integrity) => integrity,
            ControlledIntegrityOutcome::Fallback(reason) => {
                return Ok(OldestTimeSeriesEntriesOutcome::Fallback(reason));
            }
        };
        if integrity.expected_total != integrity.manifest_total {
            return Ok(OldestTimeSeriesEntriesOutcome::Fallback(
                CORRUPT_BUCKET_METADATA,
            ));
        }
        let mut partitions = integrity
            .expected_counts
            .keys()
            .filter(|bucket| bucket.start_seconds <= before.0)
            .map(|bucket| bucket.partition.as_str())
            .collect::<Vec<_>>();
        partitions.dedup();
        let mut found = OldestTimeSeriesEntries {
            ids: Vec::new(),
            memory: controls.reserve_query_memory(0)?,
        };
        let request = OldestEntriesRequest {
            tx: &tx,
            index: &index,
            before,
            limit,
            controls,
        };
        for partition in partitions {
            if found.ids.len() >= limit {
                break;
            }
            let read = self.read_oldest_partition_entries(&request, partition, &mut found)?;
            let incomplete = integrity
                .expected_counts
                .iter()
                .filter(|(bucket, _)| {
                    bucket.partition == partition
                        && bucket.start_seconds <= before.0
                        && read
                            .stopped_in
                            .is_none_or(|stopped| bucket.start_seconds < stopped)
                })
                .any(|(bucket, expected)| read.counts.get(bucket) != Some(expected));
            if incomplete {
                return Ok(OldestTimeSeriesEntriesOutcome::Fallback(
                    INCOMPLETE_BUCKET_MEMBERSHIP,
                ));
            }
        }
        Ok(OldestTimeSeriesEntriesOutcome::Native(found))
    }

    fn read_oldest_partition_entries(
        &self,
        request: &OldestEntriesRequest<'_>,
        partition: &str,
        found: &mut OldestTimeSeriesEntries,
    ) -> Result<PartitionEntries, CassieError> {
        let (relation_id, index_id) = Self::time_series_storage_ids(request.index)?;
        let data_prefix = Self::time_series_index_data_prefix(relation_id, index_id);
        let mut read = PartitionEntries {
            counts: BTreeMap::new(),
            stopped_in: None,
        };
        let mut next_key: Option<Vec<u8>> = None;
        loop {
            check_controls(request.controls)?;
            let mut query = time_series_scan_query(
                relation_id,
                index_id,
                Some(partition),
                None,
                Some(request.before.0.saturating_add(1)),
            )
            .limit(CONTROLLED_PAGE_ENTRIES);
            if let Some(start) = next_key.take() {
                query = query.start_key(start.into());
            }
            let mut entries = 0usize;
            for entry in request.tx.scan(&query).map_err(CassieError::from)? {
                let (key, value) = entry.map_err(CassieError::from)?;
                check_controlled_entry(self, request.controls)?;
                entries += 1;
                let decoded = decode_time_series_hits(
                    vec![(key.to_vec(), value.to_vec())],
                    &data_prefix,
                    &request.index.name,
                )?;
                let (Some(hit), Some((bucket, _))) = (
                    decoded.hits.into_iter().next(),
                    decoded.observed_counts.into_iter().next(),
                ) else {
                    return Err(CassieError::Parse(
                        "missing decoded time-series hit".to_string(),
                    ));
                };
                if hit.instant >= request.before || found.ids.len() >= request.limit {
                    read.stopped_in = Some(bucket.start_seconds);
                    return Ok(read);
                }
                *read.counts.entry(bucket).or_default() += 1;
                found
                    .memory
                    .try_grow(hit.id.len().saturating_add(size_of::<String>()))?;
                found.ids.push(hit.id);
                let mut start = key.to_vec();
                start.push(0);
                next_key = Some(start);
            }
            if entries < CONTROLLED_PAGE_ENTRIES {
                return Ok(read);
            }
        }
    }
}
