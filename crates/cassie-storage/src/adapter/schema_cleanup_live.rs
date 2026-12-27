//! Foreground cleanup walks the physical database owners captured at entry.

use std::sync::Arc;

use cntryl_midge::{ColumnFamilyHandle, MidgeError, TransactionMode};

use crate::adapter::{
    collect_scan, CassieError, DataReadTransaction, Midge, Query, RawStorageEntry,
};

use super::{decode_pending_schema_cleanup, PendingSchemaCleanup};

#[cfg(any(test, feature = "storage-test-hooks"))]
#[path = "schema_cleanup_live/capture_test_hook.rs"]
mod capture_test_hook;
#[cfg(test)]
#[path = "schema_cleanup_owner_tests.rs"]
mod owner_tests;

#[derive(Debug)]
struct LiveDatabaseOwner {
    name: String,
    family: ColumnFamilyHandle,
}

impl LiveDatabaseOwner {
    fn is_current(&self, midge: &Midge) -> bool {
        midge
            .database_families
            .read()
            .get(&self.name)
            .is_some_and(|current| {
                current.handle.id() == self.family.id()
                    && current.handle.name() == self.family.name()
            })
    }

    fn is_retired_native_family_error(&self, midge: &Midge, error: &CassieError) -> bool {
        matches!(error, CassieError::Native(MidgeError::InvalidArgument(message))
            if message == &format!("column family {} does not exist", self.family.id()))
            && !self.is_current(midge)
    }
}

/// A deferred schema cleanup paired with its original physical database.
#[derive(Debug)]
#[doc(hidden)]
pub struct LivePendingSchemaCleanup {
    owner: Arc<LiveDatabaseOwner>,
    cleanup: PendingSchemaCleanup,
}

impl LivePendingSchemaCleanup {
    #[must_use]
    pub const fn blocked_by_epoch(&self) -> u64 {
        self.cleanup.blocked_by_epoch
    }
}

impl Midge {
    /// The commit generation a cleanup check would begin at, or `None` when a
    /// check at this generation already left nothing pending: no durable write
    /// landed since, so no new marker can exist. This holds for cloud storage and
    /// writer handoff too: an open engine shows only the commits of its own
    /// process, and a successor that wrote markers has fenced this one.
    #[doc(hidden)]
    #[must_use]
    pub fn schema_cleanup_check_generation(&self) -> Option<u64> {
        let generation = crate::adapter::transactions::native_commit_generation();
        (self
            .schema_cleanup_clean_generation
            .load(std::sync::atomic::Ordering::Acquire)
            != generation)
            .then_some(generation)
    }

    /// Records that a check begun at `generation` left nothing pending.
    #[doc(hidden)]
    pub fn record_schema_cleanup_clean(&self, generation: u64) {
        self.schema_cleanup_clean_generation
            .store(generation, std::sync::atomic::Ordering::Release);
    }

    /// Enumerates the durable markers of each database captured for this live pass.
    ///
    /// # Errors
    ///
    /// Returns an error when the current storage owners cannot be read or decoded.
    #[doc(hidden)]
    pub fn pending_live_schema_cleanups(
        &self,
    ) -> Result<Vec<LivePendingSchemaCleanup>, CassieError> {
        self.ensure_families_ready()?;
        let owners = self
            .database_families
            .read()
            .iter()
            .map(|(name, database)| LiveDatabaseOwner {
                name: name.clone(),
                family: database.handle.clone(),
            })
            .collect::<Vec<_>>();
        #[cfg(any(test, feature = "storage-test-hooks"))]
        capture_test_hook::observe_capture(self, &owners);

        let query = Query::new().prefix(Self::schema_cleanup_prefix().into());
        let mut scanned = Vec::new();
        for owner in owners {
            if !owner.is_current(self) {
                continue;
            }
            let rows = match self.scan_live_cleanup_owner(&owner, &query) {
                Ok(rows) => rows,
                Err(error) if owner.is_retired_native_family_error(self, &error) => continue,
                Err(error) => return Err(error),
            };
            if !rows.is_empty() && owner.is_current(self) {
                scanned.push((owner, rows));
            }
        }

        let mut cleanups = Vec::new();
        for (owner, rows) in scanned {
            let owner = Arc::new(owner);
            for (_, raw) in rows {
                cleanups.push(LivePendingSchemaCleanup {
                    owner: Arc::clone(&owner),
                    cleanup: decode_pending_schema_cleanup(&raw)?,
                });
            }
        }
        cleanups.sort_by(|left, right| left.cleanup.cleanup_id.cmp(&right.cleanup.cleanup_id));
        Ok(cleanups)
    }

    fn scan_live_cleanup_owner(
        &self,
        owner: &LiveDatabaseOwner,
        query: &Query,
    ) -> Result<Vec<RawStorageEntry>, CassieError> {
        let family = owner.family.id();
        let tx = if let Some(tx) = self.statement_data_read_for_family(family) {
            tx
        } else {
            DataReadTransaction::fresh(self.begin_adapter_tx(family, TransactionMode::ReadOnly)?)
        };
        let scan = tx.scan(query).map_err(CassieError::from)?;
        collect_scan(scan)
    }

    /// Completes a live marker while its exact database is still current.
    ///
    /// # Errors
    ///
    /// Returns a current owner's validation, recovery, or storage error.
    #[doc(hidden)]
    pub fn complete_live_pending_schema_cleanup(
        &self,
        pending: &LivePendingSchemaCleanup,
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(pending.cleanup.collection());
        let gate = self.collection_write_gate(&collection);
        let _guard = gate.lock();
        let owner = &pending.owner;
        let mut is_pending = false;
        self.publication
            .family(owner.family.id())
            .with_current_cleanup_owner(
                || owner.is_current(self),
                || {
                    let database = crate::catalog::relation_database_name(&collection);
                    if !database
                        .as_deref()
                        .unwrap_or(&self.default_database)
                        .eq_ignore_ascii_case(&owner.name)
                    {
                        return Err(CassieError::Parse(
                            "pending schema cleanup belongs to a different database family"
                                .to_owned(),
                        ));
                    }
                    let key = Self::schema_cleanup_key(
                        pending.cleanup.collection(),
                        &pending.cleanup.cleanup_id,
                    );
                    let tx = self.begin_data_readonly_tx_for(&collection)?;
                    is_pending = tx.get(&key).map_err(CassieError::from)?.is_some();
                    Ok(())
                },
            )?;
        // Other commits continue from here on. The marker keeps DROP DATABASE
        // away, and the gate keeps anyone else from completing the marker.
        if !is_pending {
            return Ok(());
        }
        self.complete_pending_schema_cleanup(&pending.cleanup)
    }
}
