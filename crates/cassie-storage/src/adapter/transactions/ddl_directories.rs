//! Rebase aggregate DDL directories without weakening object preimages.

use std::collections::BTreeSet;
use std::mem::size_of;

use cassie_core::request::accounted::retained::{add, mul};

use super::{CassieError, ExpectedStorageValue, Midge, StorageMutation, StorageOverlay};
use crate::adapter::error::TransactionErrorKind;
use crate::adapter::{QueryMemoryReservation, StorageRequestContext, TransactionMode};

impl Midge {
    /// Compose the transaction's membership changes over the latest catalog
    /// directories. The caller has already validated catalog independence and
    /// holds the owning database publication gate through the durable commit.
    /// # Errors
    /// Returns an error if a directory preimage is missing, a membership change
    /// overlaps, or the directory cannot be read, decoded, or admitted.
    #[doc(hidden)]
    pub fn rebase_transactional_ddl_directories(
        &self,
        database: &str,
        overlay: &mut StorageOverlay,
        controls: &StorageRequestContext<'_>,
    ) -> Result<QueryMemoryReservation, CassieError> {
        let keys = [Self::collections_key(), Self::namespaces_key()];
        let mut memory = controls.reserve_query_memory(0)?;
        if !keys.iter().any(|key| overlay.changes.contains_key(key)) {
            return Ok(memory);
        }
        let tx = self.begin_raw_database_adapter_tx(database, TransactionMode::ReadOnly)?;
        let mut prepared = [None, None];
        for (key, slot) in keys.iter().zip(&mut prepared) {
            controls.check_interruption()?;
            if let Some(change) = overlay.changes.get(key) {
                let latest = tx.get(key).map_err(CassieError::from)?;
                *slot = rebase_directory(change, latest.as_deref(), controls)?;
            }
        }

        // A failed second directory must leave both original mutations intact.
        // No fallible work remains once the replacements start moving.
        controls.check_interruption()?;
        for (key, replacement) in keys.iter().zip(prepared) {
            if let (Some(change), Some(mut ready)) = (overlay.changes.get_mut(key), replacement) {
                *change = ready.change;
                ready.memory.shrink_to(ready.retained);
                memory.absorb(ready.memory);
            }
        }
        Ok(memory)
    }
}

struct PreparedDirectory {
    change: StorageMutation,
    retained: usize,
    memory: QueryMemoryReservation,
}

fn rebase_directory(
    change: &StorageMutation,
    latest: Option<&[u8]>,
    controls: &StorageRequestContext<'_>,
) -> Result<Option<PreparedDirectory>, CassieError> {
    let (before, before_capacity) = match &change.expected {
        ExpectedStorageValue::Present(value) => (Some(value.as_slice()), value.capacity()),
        ExpectedStorageValue::Missing => (None, 0),
        ExpectedStorageValue::Untracked => return Err(directory_conflict()),
    };
    if before == latest {
        return Ok(None);
    }
    let staged = change.value.as_ref().ok_or_else(directory_conflict)?;
    let original_capacity = add(before_capacity, staged.capacity())?;
    let bytes = rebase_bytes(
        before.unwrap_or_default(),
        staged,
        latest.unwrap_or_default(),
        original_capacity,
        controls,
    )?;
    let memory = controls.reserve_query_memory(bytes)?;
    let before = decode_directory(before, controls)?;
    let staged = decode_directory(Some(staged), controls)?;
    let mut merged = decode_directory(latest, controls)?;
    for name in before.difference(&staged) {
        controls.check_interruption()?;
        if !merged.remove(name) {
            return Err(directory_conflict());
        }
    }
    for name in staged.difference(&before) {
        controls.check_interruption()?;
        if !merged.insert(name.clone()) {
            return Err(directory_conflict());
        }
    }
    controls.check_interruption()?;
    let replacement = serde_json::to_vec(&merged)?;
    controls.check_interruption()?;
    let mut retained = replacement.capacity();
    // Midge asserts this exact byte preimage in the final write transaction.
    let expected = if let Some(raw) = latest {
        let copy = raw.to_vec();
        retained = add(retained, copy.capacity())?;
        ExpectedStorageValue::Present(copy)
    } else {
        ExpectedStorageValue::Missing
    };
    if retained > memory.bytes() {
        return Err(CassieError::ResourceLimit(
            "DDL directory capacity exceeded admission".to_owned(),
        ));
    }
    Ok(Some(PreparedDirectory {
        change: StorageMutation {
            value: Some(replacement),
            ttl_seconds: change.ttl_seconds,
            expected,
        },
        retained,
        memory,
    }))
}

/// Every decoded string consumes two quotes, including strings decoded
/// before a later parse error. Counting escaped quotes only overestimates.
fn member_bound(raw: &[u8], controls: &StorageRequestContext<'_>) -> Result<usize, CassieError> {
    let mut quotes = 0;
    for chunk in raw.chunks(4096) {
        controls.check_interruption()?;
        for &byte in chunk {
            if byte == b'"' {
                quotes = add(quotes, 1)?;
            }
        }
    }
    Ok(quotes.div_ceil(2))
}

/// During a byte buffer growth the old capacity is smaller than the new
/// length and the new capacity is at most twice that length or the minimum.
fn growth_bytes(length: usize, minimum: usize) -> Result<usize, CassieError> {
    Ok(add(minimum, mul(3, length)?)?)
}

fn rebase_bytes(
    before: &[u8],
    staged: &[u8],
    latest: &[u8],
    original_capacity: usize,
    controls: &StorageRequestContext<'_>,
) -> Result<usize, CassieError> {
    // The same eleven slots and full internal-node header as the shared
    // BTree accounting, with String keys and no values. Charge a full node
    // per possible member and two more per set for empty roots and splits.
    const NODE_BYTES: usize = 11 * size_of::<String>() + 16 * size_of::<usize>();
    // The root check below keeps error text to fixed descriptions and
    // numeric positions, even for an arbitrarily long malformed string.
    const DIAGNOSTIC_BYTES: usize = 4096;
    let original_members = member_bound(before, controls)?;
    let staged_members = member_bound(staged, controls)?;
    let merged_members = add(member_bound(latest, controls)?, staged_members)?;
    let members = add(add(original_members, staged_members)?, merged_members)?;
    let nodes = mul(add(members, 6)?, NODE_BYTES)?;

    // The three decoded sets own at most their raw string lengths. Staged
    // additions can also be cloned into the live set during the merge.
    let merged_input = add(staged.len(), latest.len())?;
    let input = add(before.len(), merged_input)?;
    let strings = add(input, staged.len())?;

    // serde_json can retain escaped-string scratch while rejecting a numeric
    // element. Its number parser may insert a missing exponent sign. Include
    // both growth peaks and fixed parser/diagnostic space for tiny inputs.
    let scratch = add(growth_bytes(input, 8)?, growth_bytes(add(input, 1)?, 8)?)?;

    // Six bytes per decoded byte covers every JSON escape. Include quotes,
    // separators, brackets, and to_vec's initial 128-byte allocation.
    let framing = add(2, mul(3, merged_members)?)?;
    let output = growth_bytes(add(framing, mul(6, merged_input)?)?, 128)?;

    // The native read and its exact preimage copy coexist with the original
    // mutation until both replacements have passed validation.
    let buffers = add(original_capacity, mul(2, latest.len())?)?;
    Ok([nodes, strings, scratch, output, buffers]
        .into_iter()
        .try_fold(DIAGNOSTIC_BYTES, add)?)
}

fn decode_directory(
    raw: Option<&[u8]>,
    controls: &StorageRequestContext<'_>,
) -> Result<BTreeSet<String>, CassieError> {
    controls.check_interruption()?;
    let Some(bytes) = raw else {
        return Ok(BTreeSet::new());
    };
    // A wrong top-level string would be echoed into an unbounded diagnostic.
    // Refuse it before the typed decoder. Array elements decode as String.
    for chunk in bytes.chunks(4096) {
        controls.check_interruption()?;
        if let Some(&first) = chunk
            .iter()
            .find(|&&byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        {
            if first != b'[' {
                return Err(CassieError::Parse(
                    "expected a DDL directory array".to_owned(),
                ));
            }
            break;
        }
    }
    serde_json::from_slice(bytes).map_err(CassieError::from)
}

fn directory_conflict() -> CassieError {
    CassieError::Transaction {
        kind: TransactionErrorKind::SerializationFailure,
        message: "catalog directory membership changed while a transactional DDL block was active"
            .into(),
    }
}

#[cfg(test)]
#[path = "ddl_directories_tests.rs"]
mod tests;
