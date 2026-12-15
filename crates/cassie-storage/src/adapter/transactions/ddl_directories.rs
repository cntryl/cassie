//! Rebase aggregate DDL directories without weakening object preimages.

use std::collections::BTreeSet;

use cassie_core::request::accounted::{json, retained::add};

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
        for key in keys {
            controls.check_interruption()?;
            if let Some(change) = overlay.changes.get_mut(&key) {
                let latest = tx.get(&key).map_err(CassieError::from)?;
                if let Some(reservation) = rebase_directory(change, latest.as_deref(), controls)? {
                    memory.absorb(reservation);
                }
            }
        }
        Ok(memory)
    }
}

fn rebase_directory(
    change: &mut StorageMutation,
    latest: Option<&[u8]>,
    controls: &StorageRequestContext<'_>,
) -> Result<Option<QueryMemoryReservation>, CassieError> {
    let before = match &change.expected {
        ExpectedStorageValue::Present(value) => Some(value.as_slice()),
        ExpectedStorageValue::Missing => None,
        ExpectedStorageValue::Untracked => return Err(directory_conflict()),
    };
    if before == latest {
        return Ok(None);
    }
    let staged = change.value.as_deref().ok_or_else(directory_conflict)?;
    let input_bytes = add(
        add(before.map_or(0, <[u8]>::len), staged.len())?,
        latest.map_or(0, <[u8]>::len),
    )?;
    let mut memory = controls.reserve_query_memory(json::serialized_decode_bytes(input_bytes)?)?;
    let before = decode_directory(before)?;
    controls.check_interruption()?;
    let staged = decode_directory(Some(staged))?;
    controls.check_interruption()?;
    let mut merged = decode_directory(latest)?;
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
    let replacement = serde_json::to_vec(&merged)?;
    let expected = latest.map_or(ExpectedStorageValue::Missing, |value| {
        ExpectedStorageValue::Present(value.to_vec())
    });
    drop((merged, before, staged));
    let bytes = add(replacement.capacity(), latest.map_or(0, <[u8]>::len))?;
    memory.shrink_to(bytes);
    change.value = Some(replacement);
    // Midge asserts the new preimage in the final write transaction too.
    change.expected = expected;
    Ok(Some(memory))
}

fn decode_directory(raw: Option<&[u8]>) -> Result<BTreeSet<String>, CassieError> {
    raw.map_or_else(
        || Ok(BTreeSet::new()),
        |bytes| serde_json::from_slice(bytes).map_err(CassieError::from),
    )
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
