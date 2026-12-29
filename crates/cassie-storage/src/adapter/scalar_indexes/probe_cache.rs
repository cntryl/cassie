//! Scalar index probe results kept across statements.
//!
//! An indexed join probes the same index keys on every execution of a
//! repeated statement. A probe's result is the ordered list of index entries
//! one snapshot read for one query; it is held in a `RowCache` under the
//! index's relation and the snapshot's publication epoch, so it serves another
//! snapshot only while that relation has not changed after the older of the
//! two epochs. A write to a scalar index entry changes its relation (see
//! `AdapterTransaction::record_index_write`), as a heap row write does.
//!
//! A hit replays the recorded entries through the same per-entry visitor,
//! controls and memory charges as a native scan. Only small, completely
//! visited results are recorded. Threshold checks keep a separate fixed-width
//! proof: a lower bound on early stop, or an exact count on a complete scan
//! too large to fit the entry count limit.

use bytes::Bytes;

use super::ScalarIndexScanRequest;

/// The most entries one recorded probe holds.
const MAX_ENTRIES: usize = 64;
/// The most key and value bytes one recorded probe holds.
const MAX_BYTES: usize = 8 * 1024;

/// Identifies one probe: the index and every scan bound, in the scalar key
/// encoding the scan itself uses.
pub(super) struct ProbeKey {
    pub(super) relation: u64,
    pub(super) key: Vec<u8>,
}

/// The ordinary payload namespace for exactly one i64 equality component,
/// without bounds, reversal or a request limit.
pub(super) fn integer_key(relation: u64, index: u64, value: i64) -> [u8; 39] {
    let mut key = [0; 39];
    key[1..9].copy_from_slice(&relation.to_be_bytes());
    key[9..17].copy_from_slice(&index.to_be_bytes());
    key[17..21].copy_from_slice(&1_u32.to_be_bytes());
    key[21..25].copy_from_slice(&10_u32.to_be_bytes());
    key[25..35].copy_from_slice(&crate::key_codec::scalar_integer_bytes(value));
    key
}

impl ProbeKey {
    /// `None` when a bound has no scalar key encoding; the scan reports that.
    pub(super) fn new(relation: u64, index: u64, request: &ScalarIndexScanRequest) -> Option<Self> {
        let mut key = Vec::with_capacity(64);
        key.push(0);
        key.extend_from_slice(&relation.to_be_bytes());
        key.extend_from_slice(&index.to_be_bytes());
        key.extend_from_slice(
            &u32::try_from(request.equality_prefix.len())
                .ok()?
                .to_be_bytes(),
        );
        for value in &request.equality_prefix {
            push_value(&mut key, value)?;
        }
        for bound in [&request.lower_bound, &request.upper_bound] {
            match bound {
                Some(bound) => {
                    key.push(1 + u8::from(bound.inclusive));
                    push_value(&mut key, &bound.value)?;
                }
                None => key.push(0),
            }
        }
        key.push(u8::from(request.reverse));
        key.push(u8::from(request.limit.is_some()));
        if let Some(limit) = request.limit {
            key.extend_from_slice(&u64::try_from(limit).ok()?.to_be_bytes());
        }
        Some(Self { relation, key })
    }

    /// Select a disjoint namespace without holding two encoded requests.
    pub(super) fn use_count(&mut self, enabled: bool) {
        self.key[0] = u8::from(enabled);
    }
}

/// A stopped visitor proves only that the threshold was reached, even if
/// its last entry happened to be the last entry in the underlying range.
pub(super) fn count_proof(entries: u64, threshold: u64) -> Option<[u8; 9]> {
    let mut bytes = [0; 9];
    if entries >= threshold {
        bytes[0] = 1;
    } else if entries > MAX_ENTRIES as u64 {
        bytes[0] = 2;
    } else {
        return None;
    }
    bytes[1..].copy_from_slice(&entries.to_be_bytes());
    Some(bytes)
}

pub(super) fn count_answer(recorded: &[u8], threshold: u64) -> Option<bool> {
    let (&tag, bytes) = recorded.split_first()?;
    let count = u64::from_be_bytes(bytes.try_into().ok()?);
    match tag {
        1 if count >= threshold => Some(false),
        2 if count > MAX_ENTRIES as u64 => Some(count < threshold),
        _ => None,
    }
}

/// Appends one length-framed scalar key component.
fn push_value(key: &mut Vec<u8>, value: &serde_json::Value) -> Option<()> {
    let at = key.len();
    key.extend_from_slice(&[0; 4]);
    crate::key_codec::append_scalar_value(key, value).ok()?;
    let len = u32::try_from(key.len() - at - 4).ok()?;
    key[at..at + 4].copy_from_slice(&len.to_be_bytes());
    Some(())
}

fn push_len(out: &mut Vec<u8>, len: usize) {
    out.extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes());
}

fn read_len(bytes: &[u8], at: &mut usize) -> Option<usize> {
    let raw = bytes.get(*at..*at + 4)?;
    *at += 4;
    Some(u32::from_be_bytes(raw.try_into().ok()?) as usize)
}

/// Collects the entries of one scan while it stays within the recording bounds.
#[derive(Default)]
pub(super) struct Recorder {
    entries: usize,
    bytes: Vec<u8>,
    overflowed: bool,
}

impl Recorder {
    pub(super) fn push(&mut self, key: &[u8], value: &[u8]) {
        if self.overflowed {
            return;
        }
        if self.entries == MAX_ENTRIES || self.bytes.len() + key.len() + value.len() + 8 > MAX_BYTES
        {
            self.overflowed = true;
            self.bytes = Vec::new();
            return;
        }
        self.entries += 1;
        push_len(&mut self.bytes, key.len());
        self.bytes.extend_from_slice(key);
        push_len(&mut self.bytes, value.len());
        self.bytes.extend_from_slice(value);
    }

    /// The recorded entries, unless the scan exceeded the bounds.
    pub(super) fn finish(self) -> Option<Vec<u8>> {
        (!self.overflowed).then_some(self.bytes)
    }
}

/// Visits each recorded `(key, value)` entry in scan order.
pub(super) fn replay<E>(
    recorded: &Bytes,
    mut visit: impl FnMut(&[u8], &[u8]) -> Result<bool, E>,
) -> Result<(), E> {
    let mut at = 0;
    while at < recorded.len() {
        let Some((key, value)) = next_entry(recorded, &mut at) else {
            return Ok(());
        };
        if !visit(key, value)? {
            return Ok(());
        }
    }
    Ok(())
}

fn next_entry<'a>(recorded: &'a [u8], at: &mut usize) -> Option<(&'a [u8], &'a [u8])> {
    let key_len = read_len(recorded, at)?;
    let key = recorded.get(*at..*at + key_len)?;
    *at += key_len;
    let value_len = read_len(recorded, at)?;
    let value = recorded.get(*at..*at + value_len)?;
    *at += value_len;
    Some((key, value))
}

#[cfg(test)]
#[path = "probe_cache_tests.rs"]
mod tests;
