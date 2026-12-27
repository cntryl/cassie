//! Savepoint payloads exclude the transaction-wide retained read view.

#[cfg(test)]
mod authority_test_hooks;

use std::mem::size_of;
use std::sync::Arc;

use super::{
    CassieSession, Catalog, SessionSavepoint, SessionTransactionStatus,
    MAX_SAVEPOINTS_PER_TRANSACTION,
};
use crate::app::transaction_unique_waits::ClaimMark;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use cassie_storage::adapter::QueryStorageRequest;

impl CassieSession {
    #[cfg(any(test, feature = "transport-test-hooks"))]
    #[doc(hidden)]
    #[must_use]
    pub fn rollback_epoch_for_test(&self) -> u64 {
        self.transaction.lock().rollback_epoch
    }

    #[doc(hidden)]
    pub fn create_savepoint(&self, name: &str) -> Result<(), CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        match transaction.status {
            SessionTransactionStatus::InTransaction => {}
            SessionTransactionStatus::Failed => return Err(CassieError::failed_transaction()),
            SessionTransactionStatus::Idle => {
                return Err(CassieError::savepoint_outside_transaction("SAVEPOINT"));
            }
        }
        if transaction.savepoints.len() >= MAX_SAVEPOINTS_PER_TRANSACTION {
            return Err(CassieError::ResourceLimit(
                "savepoint limit exceeded".to_string(),
            ));
        }

        // Staged writes and intent payloads already own their charges. The
        // savepoint adds a slot, a name and at most one shared claim segment.
        let bytes = size_of::<SessionSavepoint>()
            + size_of::<QueryMemoryReservation>()
            + 2 * size_of::<usize>()
            + ClaimMark::SEGMENT_BYTES
            + name.len();
        let memory = super::write_memory::controls()
            .map(|controls| controls.reserve_query_memory(bytes).map(Arc::new))
            .transpose()?;
        let writes = transaction.writes.clone();
        let conflict_intents = transaction.conflict_intents.clone();
        let modes = transaction.modes;
        let projection_write_mode = transaction.projection_write.mode();
        let catalog_overlay = transaction
            .catalog_overlay
            .as_ref()
            .map(Catalog::detached_transaction_snapshot);
        let catalog_base_version = transaction.catalog_base_version;
        let storage_overlay = transaction.storage_overlay.lock().clone();
        let private_outputs = transaction.private_outputs.clone();
        let claims = self
            .transaction_unique_waits()
            .map_or_else(ClaimMark::default, |waits| {
                waits.mark_owner_claims(transaction.unique_owner_id)
            });
        let catalog_views = transaction.catalog_views.clone();
        let session_writes = transaction.session_writes.clone();
        let constraint_timing = transaction.constraint_timing.clone();
        transaction.savepoints.push(SessionSavepoint {
            // The parser has already folded unquoted names and preserved quoted ones.
            name: name.to_owned(),
            object_mark: self.session_objects_mark(),
            modes,
            constraint_timing,
            projection_write_mode,
            writes,
            conflict_intents,
            catalog_overlay,
            catalog_base_version,
            catalog_views,
            storage_overlay,
            private_outputs,
            session_state: self.session_state_snapshot(),
            session_writes,
            claims,
            _memory: memory,
            advisory_locks: self.advisory_locks.transaction_length(),
        });
        Ok(())
    }

    #[cfg(any(test, feature = "transport-test-hooks"))]
    #[doc(hidden)]
    pub fn rollback_to_savepoint(&self, name: &str) -> Result<(), CassieError> {
        self.rollback_to_savepoint_inner(name, None, || {})
    }

    pub(crate) fn rollback_to_savepoint_for_operation(
        &self,
        name: &str,
        authority: Option<&super::FailureAuthority>,
    ) -> Result<(), CassieError> {
        self.rollback_to_savepoint_inner(name, authority, || {})
    }

    #[cfg(test)]
    pub(super) fn rollback_to_savepoint_observed(
        &self,
        name: &str,
        after_prune: impl FnOnce(),
    ) -> Result<(), CassieError> {
        self.rollback_to_savepoint_inner(name, None, after_prune)
    }

    fn rollback_to_savepoint_inner(
        &self,
        name: &str,
        authority: Option<&super::FailureAuthority>,
        after_prune: impl FnOnce(),
    ) -> Result<(), CassieError> {
        let mut transaction = self.transaction.lock();
        let index =
            prepare_savepoint_rollback(self, &mut transaction, name, authority, after_prune)?;
        restore_savepoint_modes(&mut transaction, index);
        transaction.writes = transaction.savepoints[index].writes.clone();
        let conflict_intents = transaction.savepoints[index].conflict_intents.clone();
        let catalog_overlay = transaction.savepoints[index]
            .catalog_overlay
            .as_ref()
            .map(Catalog::detached_transaction_snapshot);
        let catalog_base_version = transaction.savepoints[index].catalog_base_version;
        let storage_overlay = transaction.savepoints[index].storage_overlay.clone();
        let private_outputs = transaction.savepoints[index].private_outputs.clone();
        let session_state = transaction.savepoints[index].session_state.clone();
        transaction.session_writes = transaction.savepoints[index].session_writes.clone();
        let object_mark = transaction.savepoints[index].object_mark;
        let unique_owner_id = transaction.unique_owner_id;
        #[cfg(test)]
        let restored_epoch = transaction.rollback_epoch;
        self.advisory_locks
            .truncate_transaction(transaction.savepoints[index].advisory_locks);
        transaction.conflict_intents = conflict_intents;
        transaction.catalog_overlay = catalog_overlay;
        transaction.catalog_base_version = catalog_base_version;
        transaction.catalog_views = transaction.savepoints[index].catalog_views.clone();
        *transaction.storage_overlay.lock() = storage_overlay;
        transaction.private_outputs = private_outputs;
        transaction.savepoints.truncate(index + 1);
        transaction.status = SessionTransactionStatus::InTransaction;
        self.retire_schema_context();
        if let Some(waits) = self.transaction_unique_waits() {
            let restored =
                waits.restore_owner_claims(unique_owner_id, &transaction.savepoints[index].claims);
            if let Err(error) = restored {
                drop(transaction);
                #[cfg(test)]
                authority_test_hooks::after_restore_error(
                    self,
                    unique_owner_id,
                    restored_epoch,
                    &error,
                );
                return Err(error);
            }
        }
        self.restore_session_state(session_state);
        self.rollback_session_objects_to(object_mark);
        #[cfg(test)]
        self.observe_savepoint_cleanup_for_test();
        drop(transaction);
        Ok(())
    }

    /// Releases what a failed transaction claimed. `ROLLBACK TO` can return to
    /// its last savepoint, so the claims made before that one stay.
    pub(super) fn release_failed_claims(&self, transaction: &super::SessionTransactionState) {
        self.advisory_locks.truncate_transaction(
            transaction
                .savepoints
                .last()
                .map_or(0, |savepoint| savepoint.advisory_locks),
        );
        let Some(waits) = self.transaction_unique_waits() else {
            return;
        };
        let owner = transaction.unique_owner_id;
        let kept = transaction
            .savepoints
            .last()
            .is_some_and(|savepoint| waits.restore_owner_claims(owner, &savepoint.claims).is_ok());
        if !kept {
            waits.release_owner(owner);
        }
    }

    pub(crate) fn release_savepoint(&self, name: &str) -> Result<(), CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        match transaction.status {
            SessionTransactionStatus::InTransaction => {}
            SessionTransactionStatus::Failed => return Err(CassieError::failed_transaction()),
            SessionTransactionStatus::Idle => {
                return Err(CassieError::savepoint_outside_transaction(
                    "RELEASE SAVEPOINT",
                ));
            }
        }

        let index = savepoint_index(&transaction, name)?;

        // As in PostgreSQL, the access mode is the only setting that a release
        // gives back. `SET TRANSACTION READ ONLY` holds for the subtransaction.
        transaction.modes.read_only = transaction.savepoints[index].modes.read_only;
        transaction.savepoints.truncate(index);
        if let Some(waits) = self.transaction_unique_waits() {
            waits.compact_owner_claims(transaction.unique_owner_id);
        }
        Ok(())
    }
}

fn prepare_savepoint_rollback(
    session: &CassieSession,
    transaction: &mut super::SessionTransactionState,
    name: &str,
    authority: Option<&super::FailureAuthority>,
    after_prune: impl FnOnce(),
) -> Result<usize, CassieError> {
    session.ensure_given_operation_current_locked(transaction, authority)?;
    if !matches!(
        transaction.status,
        SessionTransactionStatus::InTransaction | SessionTransactionStatus::Failed
    ) {
        return Err(CassieError::savepoint_outside_transaction(
            "ROLLBACK TO SAVEPOINT",
        ));
    }

    let index = savepoint_index(transaction, name)?;
    let previous_epoch = transaction.rollback_epoch;
    transaction.rollback_epoch = previous_epoch.checked_add(1).ok_or_else(|| {
        CassieError::ResourceLimit("savepoint rollback epoch exhausted".to_owned())
    })?;
    let adopted = authority
        .is_some_and(|authority| authority.advance_savepoint(session, transaction, previous_epoch));
    if transaction.savepoints[index]
        .storage_overlay
        .has_sequence_cursors()
    {
        #[cfg(test)]
        authority_test_hooks::before_prune(session, transaction.rollback_epoch);
        let pruning = (|| {
            let controls = crate::midge::adapter::PublicationControlScope::current_query_controls()
                .ok_or_else(|| {
                    CassieError::Unsupported(
                        "savepoint sequence recovery requires query controls".into(),
                    )
                })?;
            transaction.savepoints[index]
                .storage_overlay
                .prune_sequence_cursors_with(
                    transaction.savepoints[..=index]
                        .iter()
                        .map(|savepoint| &savepoint.storage_overlay),
                    &controls.storage_request(),
                )
                .map_err(CassieError::from)
        })();
        if let Err(error) = pruning {
            transaction.rollback_epoch = previous_epoch;
            if adopted {
                if let Some(authority) = authority {
                    authority.revert_savepoint(session, transaction, previous_epoch);
                }
            }
            return Err(error);
        }
        after_prune();
    }
    Ok(index)
}

fn savepoint_index(
    transaction: &super::SessionTransactionState,
    name: &str,
) -> Result<usize, CassieError> {
    transaction
        .savepoints
        .iter()
        .rposition(|savepoint| savepoint.name == name)
        .ok_or_else(|| CassieError::missing_savepoint(name))
}

/// Restores the transaction modes and projection write declaration recorded by
/// a savepoint. Sticky projection effect history is deliberately left alone.
fn restore_savepoint_modes(transaction: &mut super::SessionTransactionState, index: usize) {
    let savepoint = &transaction.savepoints[index];
    let (modes, projection_write_mode) = (savepoint.modes, savepoint.projection_write_mode);
    transaction.constraint_timing = savepoint.constraint_timing.clone();
    transaction.modes = modes;
    transaction
        .projection_write
        .restore_mode(projection_write_mode);
}
