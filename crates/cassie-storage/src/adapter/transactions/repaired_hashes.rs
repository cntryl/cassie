//! A staged schema change beside a repair of its table's hashes.

use super::{
    AdapterTransaction, CassieError, ExpectedStorageValue, Midge, StorageMutation, StorageOverlay,
    TransactionMode,
};
use crate::adapter::maintenance::{MaintenanceDebt, PROJECTION_HASH_ARTIFACT};
use crate::adapter::projections::projection_fields_without_hashes;
use crate::adapter::StorageRequestContext;

impl Midge {
    /// Lets a change that rewrites a table replace hashes that were completed
    /// since it read them (#2794).
    ///
    /// The change computed its own hashes from the rows, and the commit still
    /// requires the write generation that those rows had. The caller keeps the
    /// repair out until the commit ends.
    ///
    /// # Errors
    /// Returns an error if a stored record cannot be read.
    #[doc(hidden)]
    pub fn rebase_staged_changes_over_hash_repair(
        &self,
        database: &str,
        overlay: &mut StorageOverlay,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        let prefix = Self::maintenance_debt_prefix();
        let marked = overlay
            .changes
            .range(prefix.clone()..)
            .take_while(|(key, _)| key.starts_with(&prefix))
            .filter_map(|(key, change)| {
                let ExpectedStorageValue::Present(raw) = &change.expected else {
                    return None;
                };
                let marker = serde_json::from_slice::<MaintenanceDebt>(raw).ok()?;
                (marker.artifact == PROJECTION_HASH_ARTIFACT)
                    .then(|| (key.clone(), marker.collection))
            })
            .collect::<Vec<_>>();
        if marked.is_empty() {
            return Ok(());
        }
        let tx = self.begin_raw_database_adapter_tx(database, TransactionMode::ReadOnly)?;
        for (marker, collection) in marked {
            controls.check_interruption()?;
            let repaired = tx.get(&marker).map_err(CassieError::from)?.is_none();
            if repaired && requires_stored_generation(&tx, overlay, &collection)? {
                expect_repaired_hashes(&tx, overlay, &collection, controls)?;
            }
        }
        Ok(())
    }
}

impl StorageOverlay {
    /// Whether the change writes or removes the stored record of `collection`.
    #[must_use]
    pub fn stores_projection_record(&self, collection: &str) -> bool {
        self.changes
            .contains_key(&Midge::projection_key(collection))
    }
}

/// Whether the commit fails unless the rows are those that the change read.
fn requires_stored_generation(
    tx: &AdapterTransaction,
    overlay: &StorageOverlay,
    collection: &str,
) -> Result<bool, CassieError> {
    let key = Midge::collection_generation_key(collection);
    let Some(ExpectedStorageValue::Present(expected)) =
        overlay.changes.get(&key).map(|change| &change.expected)
    else {
        return Ok(false);
    };
    let stored = tx.get(&key).map_err(CassieError::from)?;
    Ok(stored.is_some_and(|stored| stored[..] == expected[..]))
}

fn expect_repaired_hashes(
    tx: &AdapterTransaction,
    overlay: &mut StorageOverlay,
    collection: &str,
    controls: &StorageRequestContext<'_>,
) -> Result<(), CassieError> {
    for prefix in [
        Midge::row_hash_prefix(collection),
        Midge::range_hash_prefix(collection),
    ] {
        let records = overlay
            .changes
            .range_mut(prefix.clone()..)
            .take_while(|(key, _)| key.starts_with(&prefix));
        for (key, change) in records {
            controls.check_interruption()?;
            expect_stored(tx, key, change)?;
        }
    }
    for key in [
        Midge::maintenance_debt_key(collection, PROJECTION_HASH_ARTIFACT),
        Midge::root_hash_key(collection),
    ] {
        if let Some(change) = overlay.changes.get_mut(&key) {
            expect_stored(tx, &key, change)?;
        }
    }
    let key = Midge::projection_key(collection);
    let Some(change) = overlay.changes.get_mut(&key) else {
        return Ok(());
    };
    let (ExpectedStorageValue::Present(before), Some(stored)) =
        (&change.expected, tx.get(&key).map_err(CassieError::from)?)
    else {
        return Ok(());
    };
    // Anything else that changed in the record is still a conflict.
    let fields = projection_fields_without_hashes(before);
    if fields.is_some() && fields == projection_fields_without_hashes(&stored) {
        change.expected = ExpectedStorageValue::Present(stored.to_vec());
    }
    Ok(())
}

fn expect_stored(
    tx: &AdapterTransaction,
    key: &[u8],
    change: &mut StorageMutation,
) -> Result<(), CassieError> {
    if !matches!(change.expected, ExpectedStorageValue::Untracked) {
        let stored = tx.get(key).map_err(CassieError::from)?;
        change.expected = stored.map_or(ExpectedStorageValue::Missing, |stored| {
            ExpectedStorageValue::Present(stored.to_vec())
        });
    }
    Ok(())
}
