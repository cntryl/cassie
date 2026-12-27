//! The column key layout is shared with key_encoding::hot_indexes. Numeric
//! components are fixed-width big-endian values, even when they contain NUL.

use std::mem::size_of;

use super::{
    CassieError, ColumnBatchMetadata, ColumnBatchSegmentMeta, Midge, Reason, StorageRequestContext,
};
use crate::adapter::{AdapterTransaction, Query};

enum Entry {
    Current,
    Obsolete,
    Unknown,
}

/// One physical scan, with only a manifest-sized directory of borrowed
/// segment descriptors. Each key is unique in this read snapshot.
pub(super) fn check(
    tx: &AdapterTransaction,
    metadata: &ColumnBatchMetadata,
    relation_id: u64,
    index_id: u64,
    controls: &StorageRequestContext<'_>,
    scratch: &StorageRequestContext<'_>,
) -> Result<Result<bool, Reason>, CassieError> {
    let directory_bytes = metadata
        .segments
        .len()
        .checked_mul(size_of::<&ColumnBatchSegmentMeta>())
        .ok_or_else(|| CassieError::ResourceLimit("column manifest directory overflow".into()))?;
    let _directory = controls.reserve_query_memory(directory_bytes)?;
    let mut segments = metadata.segments.iter().collect::<Vec<_>>();
    segments.sort_unstable_by_key(|segment| segment.segment_id);
    let prefix = Midge::column_batch_index_prefix(relation_id, index_id);
    let manifest = Midge::column_batch_metadata_key(relation_id, index_id);
    let mut current = 0;
    let mut obsolete = false;
    let scan = tx
        .scan(&Query::new().prefix(prefix.clone().into()))
        .map_err(CassieError::from)?;
    for entry in scan {
        controls.check_interruption()?;
        let (key, value) = entry.map_err(CassieError::from)?;
        if key.as_ref() == manifest.as_slice() {
            continue;
        }
        let _entry = scratch.reserve_query_memory(key.len().saturating_add(value.len()))?;
        match classify(&key, &prefix, metadata.next_segment_id, &segments) {
            Entry::Current => current += 1,
            Entry::Obsolete => obsolete = true,
            Entry::Unknown => return Ok(Err(Reason::InvalidMetadata)),
        }
    }
    let expected = metadata
        .segments
        .iter()
        .map(|segment| 1 + segment.field_chunks.len())
        .sum::<usize>();
    if current != expected {
        return Ok(Err(Reason::SegmentMissing));
    }
    Ok(Ok(obsolete))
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
