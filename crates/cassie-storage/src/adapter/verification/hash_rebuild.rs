//! Eager hash rebuilding and its terminal debt-publication disposition.

use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;

#[cfg(feature = "replay-benchmark-observation")]
use crate::adapter::native_metrics::HashCommitStage;
use crate::adapter::{
    collect_scan, key_encoding, maintenance::ObservedHashDebt, DocumentRef, QueryMemoryReservation,
    RawStorageEntry, StorageRequestContext,
};

use super::hash_check::row_hash_bytes;
use super::hash_metadata::{HashChanges, HashPublication};
use super::storage::{
    delete_keys_from_tx, write_range_hash_record_to_tx, write_row_hash_record_to_tx,
};
use super::{
    build_range_hash_records, build_root_hash_record, check_projection_output_failure_point,
    compute_row_hash_record, row_record, AdapterTransaction, CassieError, Midge, ProjectionMeta,
    ProjectionOutputFailurePoint, Query, RangeHashRecord, RootHashRecord, RowHashRecord, RowSchema,
    PROJECTION_OUTPUT_WRITE_BATCH_SIZE,
};

pub(super) const EAGER_HASH_REBUILD_ROW_LIMIT: u16 = 512;

pub(in crate::adapter) struct BufferedHashFinish {
    pub(in crate::adapter) relation: u64,
    pub(in crate::adapter) coalesce: bool,
    pub(in crate::adapter) debt: Option<ObservedHashDebt>,
}

pub(in crate::adapter) enum HashDebtCleanup {
    Separate,
    Consumed(Vec<u8>),
    Unmatched,
    Staged,
}

pub(in crate::adapter) enum HashRefreshError {
    RecordFailure(CassieError),
    PreserveDebt(CassieError),
}

impl From<CassieError> for HashRefreshError {
    fn from(error: CassieError) -> Self {
        Self::RecordFailure(error)
    }
}

impl From<HashRefreshError> for CassieError {
    fn from(failure: HashRefreshError) -> Self {
        match failure {
            HashRefreshError::RecordFailure(error) | HashRefreshError::PreserveDebt(error) => error,
        }
    }
}

pub(super) struct ComputedHashes {
    live_ids: BTreeSet<String>,
    pub(super) rows: Vec<RowHashRecord>,
    pub(super) ranges: Vec<RangeHashRecord>,
    pub(super) root: RootHashRecord,
}

impl ComputedHashes {
    pub(super) fn from_documents(
        collection: &str,
        row_schema: &RowSchema,
        generation: u64,
        documents: Vec<DocumentRef>,
    ) -> Self {
        let mut rows = Vec::with_capacity(documents.len());
        for document in documents {
            rows.push(compute_row_hash_record(
                collection,
                collection,
                None,
                row_schema,
                &document.id,
                &document.payload,
            ));
        }
        rows.sort_by_key(|record| record.row_id.clone());
        Self::from_rows(collection, row_schema, generation, rows)
    }

    /// `rows` are in the order of their ids.
    pub(super) fn from_rows(
        collection: &str,
        row_schema: &RowSchema,
        generation: u64,
        rows: Vec<RowHashRecord>,
    ) -> Self {
        let live_ids = rows.iter().map(|row| row.row_id.clone()).collect();
        let ranges = build_range_hash_records(collection, None, row_schema.schema_version, &rows);
        let root = build_root_hash_record(
            collection,
            None,
            row_schema.schema_version,
            generation,
            rows.len(),
            &ranges,
        );
        Self {
            live_ids,
            rows,
            ranges,
            root,
        }
    }
}

/// Whether both records state the same hash, whenever each was computed.
pub(super) fn is_same_row_hash(stored: &RowHashRecord, computed: &RowHashRecord) -> bool {
    *stored
        == RowHashRecord {
            computed_ms: stored.computed_ms,
            ..computed.clone()
        }
}

/// Whether the stored bytes state the same hash as `computed`, whenever each
/// was computed.
fn is_same_range_hash(stored: &[u8], computed: &RangeHashRecord) -> bool {
    serde_json::from_slice::<RangeHashRecord>(stored).is_ok_and(|record| {
        serde_json::to_vec(&RangeHashRecord {
            computed_ms: record.computed_ms,
            ..computed.clone()
        })
        .is_ok_and(|expected| expected == stored)
    })
}

impl Midge {
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn rebuild_projection_hashes(
        &self,
        collection: &str,
    ) -> Result<RootHashRecord, CassieError> {
        self.rebuild_counted_hashes(collection, None)
    }

    /// Rebuilds the hashes for a repair statement, which pays for the memory.
    ///
    /// # Errors
    ///
    /// Returns an error when the rebuild fails or does not fit the budget. The
    /// stored hashes are then unchanged.
    pub fn repair_projection_hashes(
        &self,
        collection: &str,
    ) -> Result<RootHashRecord, CassieError> {
        self.rebuild_counted_hashes(collection, Some(&Self::build_controls()))
    }

    fn rebuild_counted_hashes(
        &self,
        collection: &str,
        statement: Option<&StorageRequestContext<'_>>,
    ) -> Result<RootHashRecord, CassieError> {
        let name = self.canonical_collection_name(collection);
        let write_gate = self.collection_write_gate(&name);
        let _write_guard = write_gate.lock();
        // The rebuild counts all rows, so the change that a marker states would
        // be counted twice if the marker outlived it.
        let finish = {
            let tx = self.begin_data_readonly_tx_for(&name)?;
            let generation = Self::load_collection_generation_from_tx(&tx, &name)?;
            ObservedHashDebt::read(&tx, &name, generation)?
                .filter(|debt| debt.owned_bytes().is_some())
                .zip(Self::load_row_schema_from_tx(&tx, &name)?)
                .map(|(debt, schema)| BufferedHashFinish {
                    relation: schema.relation_id,
                    coalesce: true,
                    debt: Some(debt),
                })
        };
        let (root, cleanup) = self.rebuild_hashes_with(&name, finish.as_ref(), statement)?;
        if let (HashDebtCleanup::Separate, Some(debt)) =
            (cleanup, finish.and_then(|finish| finish.debt))
        {
            self.clear_counted_hash_debt(&name, &debt)?;
        }
        Ok(root)
    }

    /// Rebuilds the hashes for a caller that settles the marker itself.
    pub(in crate::adapter) fn rebuild_hashes_beside_marker(
        &self,
        collection: &str,
    ) -> Result<RootHashRecord, CassieError> {
        self.rebuild_projection_hashes_with_finish(collection, None)
            .map(|(root, _)| root)
            .map_err(CassieError::from)
    }

    #[cfg(test)]
    pub(in crate::adapter) fn rebuild_projection_hashes_inner(
        &self,
        collection: &str,
        replayable_relation: Option<u64>,
    ) -> Result<RootHashRecord, CassieError> {
        let finish = replayable_relation.map(|relation| BufferedHashFinish {
            relation,
            coalesce: true,
            debt: None,
        });
        self.rebuild_projection_hashes_with_finish(collection, finish.as_ref())
            .map(|(root, _)| root)
            .map_err(CassieError::from)
    }

    fn rebuild_projection_hashes_with_finish(
        &self,
        collection: &str,
        finish: Option<&BufferedHashFinish>,
    ) -> Result<(RootHashRecord, HashDebtCleanup), HashRefreshError> {
        self.rebuild_hashes_with(collection, finish, None)
    }

    /// The hashes of all rows, read one row at a time, and the memory that
    /// `controls` pays for them.
    fn charged_hashes(
        &self,
        collection: &str,
        row_schema: &RowSchema,
        generation: u64,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(ComputedHashes, QueryMemoryReservation), CassieError> {
        let mut memory = controls.reserve_query_memory(0)?;
        let mut rows = Vec::new();
        self.visit_table_rows(collection, |row| {
            let record = compute_row_hash_record(
                collection,
                collection,
                None,
                row_schema,
                &row.id,
                &row.payload,
            );
            // The stored record, encoded and decoded, is held beside this one.
            memory.try_grow(row_hash_bytes(&record).saturating_mul(3))?;
            rows.push(record);
            Ok::<_, CassieError>(())
        })?;
        let hashes = ComputedHashes::from_rows(collection, row_schema, generation, rows);
        Ok((hashes, memory))
    }

    fn rebuild_hashes_with(
        &self,
        collection: &str,
        finish: Option<&BufferedHashFinish>,
        statement: Option<&StorageRequestContext<'_>>,
    ) -> Result<(RootHashRecord, HashDebtCleanup), HashRefreshError> {
        let collection = self.canonical_collection_name(collection);
        let write_gate = self.collection_write_gate(&collection);
        let _write_guard = write_gate.lock();
        let row_schema = self.row_schema(&collection)?;
        if finish.is_some_and(|finish| finish.relation != row_schema.relation_id) {
            return Err(CassieError::Execution(
                "projection relation changed before hash rebuild".to_owned(),
            )
            .into());
        }
        let generation = self.collection_generation(&collection)?;
        let (hashes, _memory) = if let Some(controls) = statement {
            let (hashes, memory) =
                self.charged_hashes(&collection, &row_schema, generation, controls)?;
            (hashes, Some(memory))
        } else {
            let documents = self.scan_documents(&collection)?;
            let hashes =
                ComputedHashes::from_documents(&collection, &row_schema, generation, documents);
            (hashes, None)
        };
        let stored_rows =
            self.raw_scan_prefix_for_collection(&collection, &Self::row_hash_prefix(&collection))?;
        let stored_ranges = self
            .raw_scan_prefix_for_collection(&collection, &Self::range_hash_prefix(&collection))?;
        let changes = self.hash_changes(&collection, &hashes, stored_rows, stored_ranges);
        let root = &hashes.root;
        let contents = (hashes.rows.as_slice(), hashes.ranges.as_slice());
        if let Some(finish) = finish {
            // A write that has removed the root leaves nothing to read until this
            // one commit replaces all hashes. A root that is still there goes
            // first, so that a failure cannot leave it beside newer rows.
            if changes.len() <= PROJECTION_OUTPUT_WRITE_BATCH_SIZE
                && !self.has_stored_root(&collection)?
            {
                check_projection_output_failure_point(
                    ProjectionOutputFailurePoint::AfterRowBatches,
                )?;
                if let Some(cleanup) = self.publish_buffered_hashes(
                    &collection,
                    finish,
                    HashPublication::Eager {
                        contents,
                        root,
                        changes: &changes,
                    },
                )? {
                    return Ok((hashes.root, cleanup));
                }
            }
        }

        self.store_hash_changes(&collection, &changes)?;
        // Publish the root and metadata after all derived batches are visible.
        if let Some(finish) = finish {
            if let Some(cleanup) = self.publish_buffered_hashes(
                &collection,
                finish,
                HashPublication::Eager {
                    contents,
                    root,
                    changes: &HashChanges::default(),
                },
            )? {
                return Ok((hashes.root, cleanup));
            }
        }
        self.publish_legacy_hash_root(&collection, root)?;
        self.update_projection_hash_metadata(&collection, &hashes.rows, &hashes.ranges, root)?;
        Ok((hashes.root, HashDebtCleanup::Separate))
    }

    pub(in crate::adapter) fn publish_deferred_hashes(
        &self,
        collection: &str,
        tx: AdapterTransaction,
        row_schema: &RowSchema,
        finish: &BufferedHashFinish,
        (base_rows, current_rows): (u64, u64),
        committed: impl FnOnce(&HashDebtCleanup, ProjectionMeta),
    ) -> Result<Option<HashDebtCleanup>, HashRefreshError> {
        let stale = HashPublication::Stale {
            row_count: current_rows,
            retire_against_count: Some(base_rows),
        };
        if current_rows > u64::from(EAGER_HASH_REBUILD_ROW_LIMIT) {
            return self.publish_buffered_hashes_in_tx(tx, collection, finish, stale, committed);
        }
        if !Self::deferred_hash_rows_fit(&tx, collection, row_schema)? {
            return Ok(None);
        }
        let documents = self.scan_documents_from_tx(&tx, collection, row_schema)?;
        if u64::try_from(documents.len()).ok() != Some(current_rows) {
            return Ok(None);
        }

        // A small current table can still own a large number of old hashes
        // after deletes. Switch to stale coverage without rebuilding those keys.
        let limit = PROJECTION_OUTPUT_WRITE_BATCH_SIZE + 1;
        let scan = |prefix: Vec<u8>| {
            let query = Query::new().prefix(prefix.into()).limit(limit);
            collect_scan(tx.scan(&query).map_err(CassieError::from)?)
        };
        let stored_rows = scan(Self::row_hash_prefix(collection))?;
        let stored_ranges = scan(Self::range_hash_prefix(collection))?;
        if stored_rows.len() + stored_ranges.len() >= limit {
            return self.publish_buffered_hashes_in_tx(tx, collection, finish, stale, committed);
        }

        let generation = Self::load_collection_generation_from_tx(&tx, collection)?;
        let hashes = ComputedHashes::from_documents(collection, row_schema, generation, documents);
        let changes = self.hash_changes(collection, &hashes, stored_rows, stored_ranges);
        if changes.len() >= limit {
            return self.publish_buffered_hashes_in_tx(tx, collection, finish, stale, committed);
        }
        check_projection_output_failure_point(ProjectionOutputFailurePoint::AfterRowBatches)?;
        self.publish_buffered_hashes_in_tx(
            tx,
            collection,
            finish,
            HashPublication::Eager {
                contents: (&hashes.rows, &hashes.ranges),
                root: &hashes.root,
                changes: &changes,
            },
            committed,
        )
    }

    pub(super) fn deferred_hash_rows_fit(
        tx: &AdapterTransaction,
        collection: &str,
        row_schema: &RowSchema,
    ) -> Result<bool, CassieError> {
        let column_store = Self::load_collection_metadata_from_tx(tx, collection)?
            .is_some_and(|metadata| metadata.storage_mode.uses_column_store_storage());
        let limit = usize::from(EAGER_HASH_REBUILD_ROW_LIMIT) + 1;
        let prefix_fits = |prefix: Vec<u8>| {
            let query = Query::new().prefix(prefix.into()).limit(limit);
            tx.try_fold_scan::<_, CassieError>(&query, 0, |count, _, _| {
                Ok(ControlFlow::Continue(count + 1))
            })
            .map(|count| count < limit)
        };
        if column_store {
            Self::reject_row_store_keys_for_column_authority(tx, collection, row_schema)?;
            prefix_fits(Self::column_store_row_prefix(row_schema.relation_id))
        } else {
            Ok(prefix_fits(Self::row_prefix(row_schema.relation_id))?
                && prefix_fits(Self::doc_prefix(collection))?)
        }
    }

    fn has_stored_root(&self, collection: &str) -> Result<bool, CassieError> {
        self.begin_data_readonly_tx_for(collection)?
            .get(&Self::root_hash_key(collection))
            .map(|root| root.is_some())
            .map_err(CassieError::from)
    }

    /// Deletes the root, then stores the changes in batches.
    ///
    /// These publications are derived and rebuilt from rows. Each uses the
    /// WAL-backed buffered policy; neither root nor metadata publication
    /// promises that an acknowledged write survived a crash.
    fn store_hash_changes(
        &self,
        collection: &str,
        changes: &HashChanges<'_>,
    ) -> Result<(), CassieError> {
        let intermediate = self.write_options_buffered();
        self.delete_root_and_obsolete_hashes(collection, &changes.obsolete_keys, intermediate)?;
        for rows in changes.rows.chunks(PROJECTION_OUTPUT_WRITE_BATCH_SIZE) {
            let mut tx = self.begin_hash_stage_tx(
                collection,
                #[cfg(feature = "replay-benchmark-observation")]
                HashCommitStage::RowBatch,
            )?;
            for record in rows {
                write_row_hash_record_to_tx(&mut tx, record)?;
            }
            tx.commit(intermediate).map_err(CassieError::from)?;
        }
        check_projection_output_failure_point(ProjectionOutputFailurePoint::AfterRowBatches)?;
        for ranges in changes.ranges.chunks(PROJECTION_OUTPUT_WRITE_BATCH_SIZE) {
            let mut tx = self.begin_hash_stage_tx(
                collection,
                #[cfg(feature = "replay-benchmark-observation")]
                HashCommitStage::RangeBatch,
            )?;
            for record in ranges {
                write_range_hash_record_to_tx(&mut tx, record)?;
            }
            tx.commit(intermediate).map_err(CassieError::from)?;
        }
        Ok(())
    }

    pub(super) fn hash_changes<'a>(
        &self,
        collection: &str,
        hashes: &'a ComputedHashes,
        stored_rows: Vec<RawStorageEntry>,
        stored_ranges: Vec<RawStorageEntry>,
    ) -> HashChanges<'a> {
        let mut obsolete_keys = Vec::new();
        let rows = self.changed_row_hashes(collection, hashes, stored_rows, &mut obsolete_keys);
        let ranges = self.changed_range_hashes(
            collection,
            &hashes.ranges,
            stored_ranges,
            &mut obsolete_keys,
        );
        HashChanges {
            obsolete_keys,
            rows,
            ranges,
        }
    }

    /// The row hashes that storage does not hold yet. Keys of rows outside
    /// `live_ids` are added to `obsolete_keys`.
    fn changed_row_hashes<'a>(
        &self,
        collection: &str,
        hashes: &'a ComputedHashes,
        entries: Vec<RawStorageEntry>,
        obsolete_keys: &mut Vec<Vec<u8>>,
    ) -> Vec<&'a RowHashRecord> {
        let keep_current = self.keeps_current_hashes();
        let mut stored = HashMap::new();
        for (key, value) in entries {
            let Some(row_id) = row_record::row_id(collection, &key) else {
                continue;
            };
            if !hashes.live_ids.contains(row_id) {
                obsolete_keys.push(key);
            } else if keep_current {
                if let Some(record) = row_record::decode(collection, row_id, &value) {
                    stored.insert(record.row_id.clone(), record);
                }
            }
        }
        hashes
            .rows
            .iter()
            .filter(|record| {
                !stored
                    .get(&record.row_id)
                    .is_some_and(|stored| is_same_row_hash(stored, record))
            })
            .collect()
    }

    /// The range hashes that storage does not hold yet. Keys of ranges that
    /// no longer exist are added to `obsolete_keys`.
    pub(super) fn changed_range_hashes<'a>(
        &self,
        collection: &str,
        ranges: &'a [RangeHashRecord],
        entries: Vec<RawStorageEntry>,
        obsolete_keys: &mut Vec<Vec<u8>>,
    ) -> Vec<&'a RangeHashRecord> {
        let keep_current = self.keeps_current_hashes();
        let mut stored = entries.into_iter().collect::<HashMap<_, _>>();
        let mut changed = Vec::new();
        for range in ranges {
            let value = stored.remove(&Self::range_hash_key(collection, range.range_id));
            let current =
                keep_current && value.is_some_and(|value| is_same_range_hash(&value, range));
            if !current {
                changed.push(range);
            }
        }
        obsolete_keys.extend(stored.into_keys());
        changed
    }

    /// A staged schema change can hold newer hashes than a scan returns, so
    /// it stores every record again.
    fn keeps_current_hashes(&self) -> bool {
        !self.defers_schema_cleanup()
    }

    fn delete_root_and_obsolete_hashes(
        &self,
        collection: &str,
        obsolete_keys: &[Vec<u8>],
        options: cntryl_midge::WriteOptions,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_hash_stage_tx(
            collection,
            #[cfg(feature = "replay-benchmark-observation")]
            HashCommitStage::RootInvalidation,
        )?;
        tx.delete(Self::root_hash_key(collection))
            .map_err(CassieError::from)?;
        tx.commit(options).map_err(CassieError::from)?;

        for keys in obsolete_keys.chunks(PROJECTION_OUTPUT_WRITE_BATCH_SIZE) {
            let mut tx = self.begin_hash_stage_tx(
                collection,
                #[cfg(feature = "replay-benchmark-observation")]
                HashCommitStage::ObsoleteDelete,
            )?;
            delete_keys_from_tx(&mut tx, keys)?;
            tx.commit(options).map_err(CassieError::from)?;
        }
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn refresh_projection_hashes_after_write(
        &self,
        collection: &str,
        row_delta: i64,
    ) -> Result<(), CassieError> {
        self.refresh_projection_hashes_after_write_inner(collection, row_delta, None)
            .map(|_| ())
            .map_err(CassieError::from)
    }

    pub(in crate::adapter) fn refresh_projection_hashes_after_write_inner(
        &self,
        collection: &str,
        row_delta: i64,
        finish: Option<&BufferedHashFinish>,
    ) -> Result<HashDebtCleanup, HashRefreshError> {
        let metadata = self.projection_metadata(collection)?;
        let published_rows = metadata
            .as_ref()
            .map(|metadata| metadata.hashes.rows.row_count);
        let trusted_rows = finish
            .and_then(|finish| finish.debt.as_ref())
            .and_then(ObservedHashDebt::pending_delta)
            .zip(published_rows)
            .and_then(|(delta, count)| count.checked_add_signed(delta));
        let current_rows = if let Some(finish) = finish {
            match trusted_rows {
                Some(count) => count,
                None => self.count_visible_hash_rows(collection, finish.relation)?,
            }
        } else {
            published_rows
                .map_or(0, |count| i64::try_from(count).unwrap_or(i64::MAX))
                .saturating_add(row_delta)
                .max(0)
                .unsigned_abs()
        };
        if current_rows <= u64::from(EAGER_HASH_REBUILD_ROW_LIMIT) {
            return self
                .rebuild_projection_hashes_with_finish(
                    collection,
                    finish.filter(|finish| finish.coalesce),
                )
                .map(|(_, cleanup)| cleanup);
        }
        if let Some(finish) = finish {
            let retire_against_count = trusted_rows
                .zip(published_rows)
                .filter(|_| {
                    finish.coalesce
                        && self.native_memory_configuration().mode == "local"
                        && finish
                            .debt
                            .as_ref()
                            .is_some_and(ObservedHashDebt::is_ordinary)
                })
                .map(|(_, base)| base);
            if let Some(cleanup) = self.publish_buffered_hashes(
                collection,
                finish,
                HashPublication::Stale {
                    row_count: current_rows,
                    retire_against_count,
                },
            )? {
                return Ok(cleanup);
            }
        }
        self.mark_projection_hashes_stale(collection, current_rows)?;
        Ok(HashDebtCleanup::Separate)
    }

    /// Like `refresh_projection_hashes_after_write_inner`, for a published row
    /// count that lacks the rows of an earlier write.
    pub(in crate::adapter) fn refresh_projection_hashes_of_counted_rows(
        &self,
        collection: &str,
    ) -> Result<HashDebtCleanup, HashRefreshError> {
        let relation = self.row_schema(collection)?.relation_id;
        let rows = self.count_visible_hash_rows(collection, relation)?;
        if rows <= u64::from(EAGER_HASH_REBUILD_ROW_LIMIT) {
            return self
                .rebuild_projection_hashes_with_finish(collection, None)
                .map(|(_, cleanup)| cleanup);
        }
        self.mark_projection_hashes_stale(collection, rows)?;
        Ok(HashDebtCleanup::Separate)
    }

    /// A legacy or untrusted marker has no usable base delta. Count the
    /// authoritative row keys on one snapshot without materializing payloads.
    fn count_visible_hash_rows(&self, collection: &str, relation: u64) -> Result<u64, CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        let schema = Self::load_row_schema_from_tx(&tx, collection)?
            .ok_or_else(|| CassieError::CollectionNotFound(collection.to_owned()))?;
        if schema.relation_id != relation {
            return Err(CassieError::Execution(
                "projection relation changed before counting rows".to_owned(),
            ));
        }
        let column_store = Self::load_collection_metadata_from_tx(&tx, collection)?
            .is_some_and(|metadata| metadata.storage_mode.uses_column_store_storage());
        let prefix = if column_store {
            Self::reject_row_store_keys_for_column_authority(&tx, collection, &schema)?;
            Self::column_store_row_prefix(relation)
        } else {
            Self::row_prefix(relation)
        };
        let increment = |count: u64| {
            let next = count.checked_add(1).ok_or_else(|| {
                CassieError::ResourceLimit("projection row count exceeds u64".to_owned())
            })?;
            Ok(ControlFlow::Continue(next))
        };
        let rows = tx.try_fold_scan::<_, CassieError>(
            &Query::new().prefix(prefix.clone().into()),
            0_u64,
            |count, key, _| {
                if key_encoding::has_utf8_suffix_after_prefix(key, &prefix) {
                    increment(count)
                } else {
                    Ok(ControlFlow::Continue(count))
                }
            },
        )?;
        if column_store {
            return Ok(rows);
        }
        // Modern rows shadow legacy documents. Probe only the matching modern
        // key and keep no per-row set or decoded payloads.
        let legacy = Self::doc_prefix(collection);
        tx.try_fold_scan(
            &Query::new().prefix(legacy.clone().into()),
            rows,
            |count, key, _| {
                let Some(id) = key_encoding::utf8_suffix_after_prefix(key, &legacy) else {
                    return Ok(ControlFlow::Continue(count));
                };
                if id.is_empty() || tx.get(&Self::row_key(relation, &id))?.is_some() {
                    return Ok(ControlFlow::Continue(count));
                }
                increment(count)
            },
        )
    }
}

#[cfg(test)]
#[path = "hash_rebuild_tests.rs"]
mod tests;
