//! The column key layout is shared with `key_encoding::hot_indexes`. Numeric
//! components are fixed-width big-endian values, even when they contain NUL.

use std::mem::size_of;

use super::{
    CassieError, ColumnBatchMetadata, ColumnBatchSegmentMeta, Midge, Reason, StorageRequestContext,
};
use crate::adapter::{key_encoding, AdapterTransaction, Query, QueryMemoryReservation};
use crate::catalog::IndexMeta;

const CLEANUP_KEYS: usize = 64;

enum Entry {
    Current,
    Obsolete,
    Unknown,
}

/// The manifest directory is charged separately from the decoded workspace.
pub(super) struct Directory<'a> {
    metadata: &'a ColumnBatchMetadata,
    prefix: Vec<u8>,
    manifest: Vec<u8>,
    segments: Vec<&'a ColumnBatchSegmentMeta>,
    _memory: QueryMemoryReservation,
}

impl<'a> Directory<'a> {
    pub(super) fn new(
        metadata: &'a ColumnBatchMetadata,
        relation_id: u64,
        index_id: u64,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Self, CassieError> {
        let bytes = metadata
            .segments
            .len()
            .checked_mul(size_of::<&ColumnBatchSegmentMeta>())
            .ok_or_else(|| {
                CassieError::ResourceLimit("column manifest directory overflow".into())
            })?;
        let memory = controls.reserve_query_memory(bytes)?;
        let mut segments = metadata.segments.iter().collect::<Vec<_>>();
        segments.sort_unstable_by_key(|segment| segment.segment_id);
        Ok(Self {
            metadata,
            prefix: Midge::column_batch_index_prefix(relation_id, index_id),
            manifest: Midge::column_batch_metadata_key(relation_id, index_id),
            segments,
            _memory: memory,
        })
    }

    /// One physical scan. Each key is unique in this read snapshot.
    pub(super) fn check(
        &self,
        tx: &AdapterTransaction,
        scratch: &StorageRequestContext<'_>,
    ) -> Result<Result<bool, Reason>, CassieError> {
        let mut current = 0;
        let mut obsolete = false;
        let scan = tx
            .scan(&Query::new().prefix(self.prefix.clone().into()))
            .map_err(CassieError::from)?;
        for entry in scan {
            scratch.check_interruption()?;
            let (key, value) = entry.map_err(CassieError::from)?;
            if key.as_ref() == self.manifest.as_slice() {
                continue;
            }
            let _entry = scratch.reserve_query_memory(key.len().saturating_add(value.len()))?;
            match self.classify(&key) {
                Entry::Current => current += 1,
                Entry::Obsolete => obsolete = true,
                Entry::Unknown => return Ok(Err(Reason::InvalidMetadata)),
            }
        }
        let expected = self
            .segments
            .iter()
            .map(|segment| 1 + segment.field_chunks.len())
            .sum::<usize>();
        if current != expected {
            return Ok(Err(Reason::SegmentMissing));
        }
        Ok(Ok(obsolete))
    }

    /// Only after the full comparison succeeds, delete proven obsolete keys
    /// in bounded transactions, each fenced by the exact audited manifest.
    pub(super) fn cleanup(
        &self,
        midge: &Midge,
        index: &IndexMeta,
        raw: &[u8],
        controls: &StorageRequestContext<'_>,
        scratch: &StorageRequestContext<'_>,
    ) -> Result<usize, CassieError> {
        let mut start = None;
        let mut peak = 0;
        loop {
            scratch.check_interruption()?;
            let mut tx = midge.begin_data_rw_tx_for(&index.collection)?;
            let mut query = Query::new().prefix(self.prefix.clone().into());
            if let Some(key) = start.take() {
                query = query.start_key(key);
            }
            let mut memory = scratch.reserve_query_memory(CLEANUP_KEYS * size_of::<Vec<u8>>())?;
            let mut obsolete = Vec::with_capacity(CLEANUP_KEYS);
            for entry in tx.scan(&query).map_err(CassieError::from)? {
                scratch.check_interruption()?;
                let (key, value) = entry.map_err(CassieError::from)?;
                if key.as_ref() == self.manifest.as_slice() {
                    continue;
                }
                let _entry = scratch.reserve_query_memory(key.len().saturating_add(value.len()))?;
                match self.classify(&key) {
                    Entry::Current => continue,
                    Entry::Unknown => return Err(changed()),
                    Entry::Obsolete => {
                        memory.try_grow(key.len().saturating_mul(2).saturating_add(1))?;
                        obsolete.push(key.to_vec());
                    }
                }
                if obsolete.len() == CLEANUP_KEYS {
                    let mut next = key.to_vec();
                    next.push(0);
                    start = Some(next.into());
                    break;
                }
            }
            if obsolete.is_empty() {
                return Ok(peak);
            }
            let _fence = controls.reserve_query_memory(raw.len())?;
            self.fence_cleanup(&mut tx, index, raw)?;
            let removed = obsolete.len();
            for key in obsolete {
                tx.delete(key).map_err(CassieError::from)?;
            }
            scratch.check_interruption()?;
            tx.commit(midge.write_options_buffered())
                .map_err(CassieError::from)?;
            midge.record_column_batch_orphan_cleanup(removed);
            peak = peak.max(removed);
            if start.is_none() {
                return Ok(peak);
            }
        }
    }

    fn fence_cleanup(
        &self,
        tx: &mut AdapterTransaction,
        index: &IndexMeta,
        raw: &[u8],
    ) -> Result<(), CassieError> {
        let collection = &index.collection;
        if Midge::load_collection_generation_from_tx(tx, collection)?
            != self.metadata.built_generation
            || Midge::lookup_index_from_tx(tx, collection, &index.name)?.as_ref() != Some(index)
            || Midge::load_collection_metadata_from_tx(tx, collection)?
                .is_some_and(|meta| Some(meta.storage_id) != index.relation_id())
            || Midge::column_batch_debt_in_snapshot(tx, collection)?
        {
            return Err(changed());
        }
        tx.assert_value(self.manifest.clone(), Some(raw.to_vec()))
            .map_err(CassieError::from)?;
        for key in [
            Midge::collection_generation_key(collection),
            Midge::index_key(collection, &index.name),
            key_encoding::collection_metadata_key(collection),
        ] {
            let bytes = tx.get(&key).map_err(CassieError::from)?;
            tx.assert_value(key, bytes.map(|raw| raw.to_vec()))
                .map_err(CassieError::from)?;
        }
        Ok(())
    }

    fn classify(&self, key: &[u8]) -> Entry {
        classify(
            key,
            &self.prefix,
            self.metadata.next_segment_id,
            &self.segments,
        )
    }
}

fn changed() -> CassieError {
    CassieError::Execution("column index changed during startup cleanup".to_owned())
}

fn classify(
    key: &[u8],
    prefix: &[u8],
    next_segment_id: u64,
    segments: &[&ColumnBatchSegmentMeta],
) -> Entry {
    let Some(suffix) = key
        .strip_prefix(prefix)
        .and_then(|key| key.strip_prefix(b"s\0"))
    else {
        return Entry::Unknown;
    };
    let Some((id, rest)) = number(suffix) else {
        return Entry::Unknown;
    };
    let Some((revision, chunk)) = number(rest) else {
        return Entry::Unknown;
    };
    if id >= next_segment_id || revision == 0 {
        return Entry::Unknown;
    }
    let field = if chunk == b"r" {
        None
    } else {
        let Some(field) = chunk
            .strip_prefix(b"f\0")
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .filter(|field| !field.is_empty())
        else {
            return Entry::Unknown;
        };
        Some(field)
    };
    let Ok(position) = segments.binary_search_by_key(&id, |segment| segment.segment_id) else {
        return Entry::Obsolete;
    };
    let segment = segments[position];
    if revision < segment.revision {
        Entry::Obsolete
    } else if revision == segment.revision
        && field.is_none_or(|name| segment.field_chunks.contains_key(name))
    {
        Entry::Current
    } else {
        Entry::Unknown
    }
}

fn number(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let (number, suffix) = bytes.split_first_chunk::<8>()?;
    Some((u64::from_be_bytes(*number), suffix.strip_prefix(b"\0")?))
}
