//! Point-mutation authority uses fixed binary relation boundaries.

use std::mem::size_of;

use super::{
    BASELINE, FAMILY_COLUMN_STORE, FAMILY_LEGACY_DOC, FAMILY_ROW, FAMILY_SCALAR_INDEX, ROOT,
};

pub(in crate::adapter) fn is_authoritative_row_key(key: &[u8]) -> bool {
    let Some(key) = key
        .strip_prefix(ROOT)
        .and_then(|key| key.strip_prefix(b"\0"))
        .and_then(|key| key.strip_prefix(BASELINE))
        .and_then(|key| key.strip_prefix(b"\0"))
    else {
        return false;
    };
    if [FAMILY_ROW, FAMILY_LEGACY_DOC].into_iter().any(|family| {
        key.strip_prefix(family)
            .is_some_and(|suffix| suffix.starts_with(b"\0"))
    }) {
        return true;
    }
    key.strip_prefix(FAMILY_COLUMN_STORE)
        .and_then(|suffix| suffix.strip_prefix(b"\0"))
        .and_then(|suffix| suffix.get(size_of::<u64>()..))
        .is_some_and(|suffix| suffix.starts_with(b"\0r\0"))
}

/// The table an authoritative row key belongs to, as far as the key tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::adapter) enum RowTable {
    Heap(u64),
    ColumnStore(u64),
    /// A legacy document names its collection only, and a heap key may be
    /// framed unlike any relation's.
    Unknown,
}

/// The table of `key`, which must satisfy [`is_authoritative_row_key`]. Equal
/// keys have equal tables.
pub(in crate::adapter) fn row_table(key: &[u8]) -> RowTable {
    if let Some(relation) = heap_row_relation(key) {
        return RowTable::Heap(relation);
    }
    column_store_relation(key).map_or(RowTable::Unknown, RowTable::ColumnStore)
}

fn column_store_relation(key: &[u8]) -> Option<u64> {
    let relation = key
        .strip_prefix(ROOT)?
        .strip_prefix(b"\0")?
        .strip_prefix(BASELINE)?
        .strip_prefix(b"\0")?
        .strip_prefix(FAMILY_COLUMN_STORE)?
        .strip_prefix(b"\0")?
        .get(..size_of::<u64>())?;
    Some(u64::from_be_bytes(relation.try_into().ok()?))
}

/// The storage relation id of a heap row key, or `None` for any other key,
/// including legacy document and column-store rows.
pub(in crate::adapter) fn heap_row_relation(key: &[u8]) -> Option<u64> {
    let relation = key
        .strip_prefix(ROOT)?
        .strip_prefix(b"\0")?
        .strip_prefix(BASELINE)?
        .strip_prefix(b"\0")?
        .strip_prefix(FAMILY_ROW)?
        .strip_prefix(b"\0")?
        .get(..size_of::<u64>())?;
    let relation = u64::from_be_bytes(relation.try_into().ok()?);
    // Accept only the exact framing a heap row of this relation has.
    key.starts_with(&super::row_prefix(relation))
        .then_some(relation)
}

/// The bounds of the heap row key space: every heap row key `k` has
/// `start <= k < end`.
fn heap_row_space() -> (Vec<u8>, Vec<u8>) {
    let mut start = Vec::with_capacity(ROOT.len() + BASELINE.len() + FAMILY_ROW.len() + 3);
    for part in [ROOT, b"\0", BASELINE, b"\0", FAMILY_ROW, b"\0"] {
        start.extend_from_slice(part);
    }
    let mut end = start.clone();
    *end.last_mut().expect("framed prefix") += 1;
    (start, end)
}

/// Whether the range `[start, end)` can hold a heap row; an empty `end`
/// leaves the range unbounded above.
pub(in crate::adapter) fn range_may_hold_heap_rows(start: &[u8], end: &[u8]) -> bool {
    let (heap_start, heap_end) = heap_row_space();
    start < heap_end.as_slice() && (end.is_empty() || end > heap_start.as_slice())
}

/// The storage relation id of a scalar index entry key, or `None` for any
/// other key. Index entries change with their relation's rows, except when an
/// index is built, repaired or written directly.
pub(in crate::adapter) fn scalar_index_relation(key: &[u8]) -> Option<u64> {
    let relation = key
        .strip_prefix(ROOT)?
        .strip_prefix(b"\0")?
        .strip_prefix(BASELINE)?
        .strip_prefix(b"\0")?
        .strip_prefix(FAMILY_SCALAR_INDEX)?
        .strip_prefix(b"\0")?
        .get(..size_of::<u64>())?;
    let relation = u64::from_be_bytes(relation.try_into().ok()?);
    let encoded = super::encoded_u64_component(relation);
    key.starts_with(&super::prefix(FAMILY_SCALAR_INDEX, &[encoded.as_slice()]))
        .then_some(relation)
}

/// Whether the range `[start, end)` can hold a scalar index entry; an empty
/// `end` leaves the range unbounded above.
pub(in crate::adapter) fn range_may_hold_scalar_index_entries(start: &[u8], end: &[u8]) -> bool {
    let mut low = Vec::with_capacity(ROOT.len() + BASELINE.len() + FAMILY_SCALAR_INDEX.len() + 3);
    for part in [ROOT, b"\0", BASELINE, b"\0", FAMILY_SCALAR_INDEX, b"\0"] {
        low.extend_from_slice(part);
    }
    let mut high = low.clone();
    *high.last_mut().expect("framed prefix") += 1;
    start < high.as_slice() && (end.is_empty() || end > low.as_slice())
}
