//! New owners of sequences after a table or column rename. A transaction keeps
//! them apart from its staged values, so that `nextval` keeps allocating
//! natively and COMMIT rewrites only the owner.

use std::sync::Arc;

use parking_lot::Mutex;

use super::{AdapterTransaction, StorageOverlay, ACTIVE_STORAGE_SCOPE};
use crate::adapter::{key_encoding, CassieError, Midge};
use crate::catalog::{SequenceMeta, SequenceOwner};

impl Midge {
    /// Gives the sequence `name`, with the stable identity `identity`, the
    /// owner it has after a rename. Inside transactional DDL the change waits
    /// for COMMIT.
    ///
    /// # Errors
    ///
    /// Returns an error if the sequence cannot be read or written.
    pub fn set_renamed_sequence_owner(
        &self,
        name: &str,
        identity: u64,
        owner: SequenceOwner,
    ) -> Result<(), CassieError> {
        if let Some(overlay) = self.staging_overlay() {
            let key = key_encoding::sequence_key(&self.canonical_collection_name(name));
            overlay
                .lock()
                .sequence_owners
                .insert(key, (identity, owner));
            return Ok(());
        }
        self.update_sequence_retrying(name, |metadata| {
            metadata.owned_by = Some(owner.clone());
            Ok(())
        })?;
        Ok(())
    }

    /// Gives a sequence that transactional DDL reads the owner an earlier
    /// rename of the transaction left for COMMIT.
    pub(crate) fn adopt_pending_sequence_owner(&self, metadata: &mut SequenceMeta) {
        if let Some(overlay) = self.staging_overlay() {
            let key = key_encoding::sequence_key(&metadata.name);
            overlay.lock().adopt_sequence_owner(&key, metadata);
        }
    }

    /// Inside transactional DDL, takes later values of the published sequence
    /// `identity` from the staged cursor until COMMIT. A rename deletes its
    /// record, which the published sequence still has.
    pub(crate) fn stage_deleted_sequence_cursor(&self, identity: u64) {
        if let Some(overlay) = self.staging_overlay() {
            overlay.lock().stage_sequence_cursor(identity);
        }
    }

    fn staging_overlay(&self) -> Option<Arc<Mutex<StorageOverlay>>> {
        ACTIVE_STORAGE_SCOPE.with(|current| {
            current
                .borrow()
                .as_ref()
                .filter(|scope| {
                    scope.midge_identity == std::ptr::from_ref(self) as usize && scope.stage_writes
                })
                .map(|scope| Arc::clone(&scope.overlay))
        })
    }
}

impl StorageOverlay {
    /// Gives a staged record of the sequence at `key` its renamed owner.
    pub(super) fn adopt_sequence_owner(&self, key: &[u8], metadata: &mut SequenceMeta) {
        if let Some((identity, owner)) = self.sequence_owners.get(key) {
            if *identity == metadata.object_id {
                metadata.owned_by = Some(owner.clone());
            }
        }
    }

    /// Writes the renamed owners into the sequences as `tx` holds them, with
    /// whatever cursor they have reached.
    pub(super) fn apply_sequence_owners(
        &self,
        tx: &mut AdapterTransaction,
    ) -> Result<(), CassieError> {
        for (key, (identity, owner)) in &self.sequence_owners {
            let Some(raw) = tx.get(key).map_err(CassieError::from)? else {
                continue;
            };
            let mut metadata: SequenceMeta = serde_json::from_slice(&raw).map_err(|error| {
                CassieError::Parse(format!("invalid sequence metadata: {error}"))
            })?;
            // A sequence created under the name since the rename is another one.
            if metadata.object_id != *identity {
                continue;
            }
            metadata.owned_by = Some(owner.clone());
            let value = serde_json::to_vec(&metadata)
                .map_err(|error| CassieError::Parse(error.to_string()))?;
            tx.put(key.clone(), value, None)
                .map_err(CassieError::from)?;
        }
        Ok(())
    }
}
