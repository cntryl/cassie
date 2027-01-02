use std::collections::{BTreeMap, BTreeSet};

use super::{
    column_values, storage_v1, validation::compatible_maintenance_manifest, CassieError,
    ColumnBatchMetadata, ColumnBatchRow, ColumnBatchSegmentMeta, IndexMeta, Midge,
};
use crate::adapter::AdapterTransaction;
use crate::column_batch_format_v1::{decode_manifest, encode_manifest};
use crate::row_blob::RowSchema;

mod segments;
use segments::{
    allocate_segment, compact_touched_ranges, split_oversized_segments, WorkingSegment,
};

/// Each commit then stays far below the size that Midge validates at once.
const GARBAGE_KEYS_PER_COMMIT: usize = 1_000;

pub(super) struct IncrementalWork {
    manifest_read_bytes: usize,
    chunk_reads: usize,
    chunk_read_bytes: usize,
    retired_keys: usize,
    splits: usize,
    compactions: usize,
    encoded: Vec<storage_v1::EncodedSegment>,
}

impl IncrementalWork {
    fn new(manifest_read_bytes: usize) -> Self {
        Self {
            manifest_read_bytes,
            chunk_reads: 0,
            chunk_read_bytes: 0,
            retired_keys: 0,
            splits: 0,
            compactions: 0,
            encoded: Vec::new(),
        }
    }

    fn load(
        &mut self,
        tx: &AdapterTransaction,
        index: &IndexMeta,
        segment: &ColumnBatchSegmentMeta,
        fields: &BTreeSet<String>,
    ) -> Result<Option<Vec<ColumnBatchRow>>, CassieError> {
        let Ok(loaded) = storage_v1::load_segment(tx, index, segment, fields)? else {
            return Ok(None);
        };
        self.chunk_reads = self.chunk_reads.saturating_add(loaded.chunks_read);
        self.chunk_read_bytes = self.chunk_read_bytes.saturating_add(loaded.encoded_bytes);
        Ok(Some(loaded.rows))
    }

    pub(super) fn record(self, midge: &Midge) {
        let source_rows = self
            .encoded
            .iter()
            .map(|segment| segment.metadata.row_count)
            .sum();
        if self.encoded.is_empty() {
            midge.record_empty_column_batch_maintenance();
        } else {
            midge.record_column_batch_build(&self.encoded, false, self.splits, source_rows);
        }
        midge.record_column_batch_orphan_cleanup(self.retired_keys);
        let mut metrics = midge.column_batch_operational_metrics.lock();
        metrics.compactions = metrics
            .compactions
            .saturating_add(metric_count(self.compactions));
        metrics.maintenance_manifest_read_bytes = metrics
            .maintenance_manifest_read_bytes
            .saturating_add(metric_count(self.manifest_read_bytes));
        metrics.maintenance_chunk_reads = metrics
            .maintenance_chunk_reads
            .saturating_add(metric_count(self.chunk_reads));
        metrics.maintenance_chunk_read_bytes = metrics
            .maintenance_chunk_read_bytes
            .saturating_add(metric_count(self.chunk_read_bytes));
    }
}

fn metric_count(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX)
}

pub(super) struct ChangedRows<'a> {
    pub(super) base_generation: u64,
    pub(super) target_generation: u64,
    pub(super) ids: &'a [String],
}

impl Midge {
    pub(super) fn stage_incremental_column_index(
        &self,
        tx: &mut AdapterTransaction,
        index: &IndexMeta,
        row_schema: &RowSchema,
        changed: &ChangedRows<'_>,
    ) -> Result<Option<IncrementalWork>, CassieError> {
        let (relation_id, index_id) = Self::column_batch_storage_ids(index)?;
        let manifest_key = Self::column_batch_metadata_key(relation_id, index_id);
        let Some(raw) = tx.get(&manifest_key).map_err(CassieError::from)? else {
            return Ok(None);
        };
        let Some(metadata) =
            compatible_maintenance_manifest(&raw, index, row_schema, changed.base_generation)?
        else {
            return Ok(None);
        };

        let mut work = IncrementalWork::new(raw.len());
        let column_store = Self::load_collection_metadata_from_tx(tx, &index.collection)?
            .is_some_and(|metadata| metadata.storage_mode.uses_column_store_storage());
        let mut refresh = Refresh {
            midge: self,
            tx,
            index,
            row_schema,
            column_store,
            fields: metadata.fields.iter().cloned().collect(),
            work: &mut work,
        };
        let mut next_segment_id = metadata.next_segment_id;
        let Some(segments) =
            refresh.update_segments(&metadata, changed.ids, &mut next_segment_id)?
        else {
            return Ok(None);
        };
        let published =
            encode_changed_segments(segments, &metadata.fields, row_schema, &mut work.encoded)?;
        let mut updated = metadata.clone();
        updated.manifest_revision = metadata
            .manifest_revision
            .checked_add(1)
            .ok_or_else(|| CassieError::ResourceLimit("manifest revision overflow".to_owned()))?;
        updated.built_generation = changed.target_generation;
        updated.next_segment_id = next_segment_id;
        updated.source_row_count = published.iter().map(|segment| segment.row_count).sum();
        updated.segments = published;
        if tx.publishes_natively() {
            tx.assert_value(manifest_key.clone(), Some(raw.to_vec()))
                .map_err(CassieError::from)?;
        }
        for segment in &work.encoded {
            storage_v1::write_segment(tx, relation_id, index_id, segment)?;
        }
        work.retired_keys =
            retire_superseded_chunks(tx, relation_id, index_id, &metadata, &updated)?;
        tx.put(manifest_key, encode_manifest(&updated)?, None)
            .map_err(CassieError::from)?;
        Ok(Some(work))
    }

    pub(super) fn garbage_collect_column_batch_revisions(
        &self,
        index: &IndexMeta,
    ) -> Result<usize, CassieError> {
        let removed = self.remove_unnamed_column_batches(index)?;
        self.record_column_batch_orphan_cleanup(removed);
        Ok(removed)
    }

    /// Removes the keys of `index` that its stored manifest does not name. A pass
    /// collects keys only, and never all of them: the values can be as large as
    /// the table.
    pub(super) fn remove_unnamed_column_batches(
        &self,
        index: &IndexMeta,
    ) -> Result<usize, CassieError> {
        let (relation_id, index_id) = Self::column_batch_storage_ids(index)?;
        let tx = self.begin_data_readonly_tx_for(&index.collection)?;
        let manifest = tx
            .get(&Self::column_batch_metadata_key(relation_id, index_id))
            .map_err(CassieError::from)?
            .and_then(|raw| decode_manifest(&raw).ok());
        let Some(manifest) = manifest else {
            return Ok(0);
        };
        let expected =
            super::validation::expected_column_batch_keys(&manifest, relation_id, index_id);
        let prefix = Self::column_batch_index_prefix(relation_id, index_id);
        let mut scan = tx
            .scan(&super::Query::new().prefix(prefix.into()))
            .map_err(CassieError::from)?;
        let mut removed = 0usize;
        loop {
            let mut keys = Vec::new();
            while keys.len() < GARBAGE_KEYS_PER_COMMIT {
                let Some(entry) = scan.next() else { break };
                let (key, _) = entry.map_err(CassieError::from)?;
                if !expected.contains(key.as_ref()) {
                    keys.push(key.to_vec());
                }
            }
            if keys.is_empty() {
                break;
            }
            self.commit_index_build_batch(&index.collection, |tx| {
                keys.iter()
                    .try_for_each(|key| tx.delete(key.clone()).map_err(CassieError::from))
            })?;
            removed = removed.saturating_add(keys.len());
        }
        Ok(removed)
    }
}

struct Refresh<'a> {
    midge: &'a Midge,
    tx: &'a AdapterTransaction,
    index: &'a IndexMeta,
    row_schema: &'a RowSchema,
    column_store: bool,
    fields: BTreeSet<String>,
    work: &'a mut IncrementalWork,
}

impl Refresh<'_> {
    fn update_segments(
        &mut self,
        metadata: &ColumnBatchMetadata,
        changed_ids: &[String],
        next_segment_id: &mut u64,
    ) -> Result<Option<Vec<WorkingSegment>>, CassieError> {
        let mut changes_by_segment = BTreeMap::<usize, Vec<&str>>::new();
        for id in changed_ids {
            let position = metadata.segments.partition_point(|segment| {
                segment
                    .row_id_end
                    .as_deref()
                    .is_some_and(|end| end <= id.as_str())
            });
            changes_by_segment.entry(position).or_default().push(id);
        }

        let mut segments = metadata
            .segments
            .iter()
            .cloned()
            .map(WorkingSegment::unchanged)
            .collect::<Vec<_>>();
        if segments.is_empty() {
            let rows = self.refresh_rows(
                Vec::new(),
                changed_ids.iter().map(String::as_str),
                &metadata.fields,
            )?;
            if !rows.is_empty() {
                segments.push(WorkingSegment::new(
                    allocate_segment(next_segment_id)?,
                    rows,
                ));
            }
        } else {
            for (position, ids) in changes_by_segment {
                let Some(segment) = segments.get_mut(position) else {
                    return Ok(None);
                };
                let Some(previous) = segment.previous.as_ref() else {
                    return Ok(None);
                };
                let Some(rows) = self
                    .work
                    .load(self.tx, self.index, previous, &self.fields)?
                else {
                    return Ok(None);
                };
                segment.rows = Some(self.refresh_rows(rows, ids.into_iter(), &metadata.fields)?);
            }
            segments.retain(|segment| segment.row_count() != 0);
            if !compact_touched_ranges(&mut segments, metadata.segment_size, self)? {
                return Ok(None);
            }
        }

        self.work.splits =
            split_oversized_segments(&mut segments, metadata.segment_size, next_segment_id)?;
        Ok(Some(segments))
    }

    fn refresh_rows<'a>(
        &self,
        rows: Vec<ColumnBatchRow>,
        ids: impl Iterator<Item = &'a str>,
        fields: &[String],
    ) -> Result<Vec<ColumnBatchRow>, CassieError> {
        let mut rows = rows
            .into_iter()
            .map(|row| (row.row_id.clone(), row))
            .collect::<BTreeMap<_, _>>();
        for id in ids {
            if let Some(document) = self.midge.document_from_tx(
                self.tx,
                &self.index.collection,
                id,
                self.row_schema,
                self.column_store,
            )? {
                rows.insert(
                    id.to_owned(),
                    ColumnBatchRow {
                        row_id: document.id,
                        values: column_values(&document.payload, fields),
                    },
                );
            } else {
                rows.remove(id);
            }
        }
        Ok(rows.into_values().collect())
    }
}

fn encode_changed_segments(
    segments: Vec<WorkingSegment>,
    fields: &[String],
    row_schema: &RowSchema,
    encoded: &mut Vec<storage_v1::EncodedSegment>,
) -> Result<Vec<ColumnBatchSegmentMeta>, CassieError> {
    let next_starts = segments
        .iter()
        .skip(1)
        .map(|segment| segment.row_id_start().map(str::to_owned))
        .chain(std::iter::once(None))
        .collect::<Vec<_>>();
    let mut published = Vec::with_capacity(segments.len());
    for (segment, row_id_end) in segments.into_iter().zip(next_starts) {
        if let Some(rows) = segment.rows {
            let revision = segment
                .previous
                .map_or(Some(1), |previous| previous.revision.checked_add(1))
                .ok_or_else(|| {
                    CassieError::ResourceLimit("column segment revision overflow".to_owned())
                })?;
            let replacement = storage_v1::encode_segment(
                segment.id, revision, &rows, fields, row_schema, row_id_end,
            )?;
            published.push(replacement.metadata.clone());
            encoded.push(replacement);
        } else if let Some(mut previous) = segment.previous {
            previous.row_id_end = row_id_end;
            published.push(previous);
        }
    }
    Ok(published)
}

fn retire_superseded_chunks(
    tx: &mut AdapterTransaction,
    relation_id: u64,
    index_id: u64,
    old: &ColumnBatchMetadata,
    new: &ColumnBatchMetadata,
) -> Result<usize, CassieError> {
    let retained = new
        .segments
        .iter()
        .map(|segment| (segment.segment_id, segment.revision))
        .collect::<BTreeSet<_>>();
    let mut retired = 0usize;
    for segment in &old.segments {
        let id = segment.segment_id;
        let revision = segment.revision;
        if retained.contains(&(id, revision)) {
            continue;
        }
        tx.delete(Midge::column_batch_row_ids_key(
            relation_id,
            index_id,
            id,
            revision,
        ))
        .map_err(CassieError::from)?;
        for field in segment.field_chunks.keys() {
            tx.delete(Midge::column_batch_field_key(
                relation_id,
                index_id,
                id,
                revision,
                field,
            ))
            .map_err(CassieError::from)?;
        }
        retired = retired.saturating_add(1 + segment.field_chunks.len());
    }
    Ok(retired)
}
