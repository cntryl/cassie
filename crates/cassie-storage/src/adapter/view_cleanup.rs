//! The delayed removal of a dropped view's record. A view that is created again
//! under the same name takes the record over, so its old removal is withdrawn.

use super::schema_cleanup::{decode_pending_schema_cleanup, PendingSchemaCleanupAction};
use super::transactions::AdapterTransaction;
use super::{collect_scan, CassieError, Midge, PendingSchemaCleanup};
use cntryl_midge::Query;
use uuid::Uuid;

impl Midge {
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn defer_drop_view(&self, view: &str, blocked_by_epoch: u64) -> Result<(), CassieError> {
        let view = self.canonical_collection_name(view);
        self.save_pending_schema_cleanup(&PendingSchemaCleanup {
            cleanup_id: Uuid::new_v4().to_string(),
            blocked_by_epoch,
            action: PendingSchemaCleanupAction::View { view: view.clone() },
        })
    }

    /// Withdraws in `tx` the removals that wait for the view `name`.
    pub(super) fn withdraw_view_cleanups(
        tx: &mut AdapterTransaction,
        name: &str,
    ) -> Result<(), CassieError> {
        let prefix = Self::schema_cleanup_name_prefix(name);
        let entries = collect_scan(
            tx.scan(&Query::new().prefix(prefix.into()))
                .map_err(CassieError::from)?,
        )?;
        for (key, value) in entries {
            let cleanup = decode_pending_schema_cleanup(&value)?;
            if matches!(cleanup.action, PendingSchemaCleanupAction::View { .. }) {
                tx.delete(key).map_err(CassieError::from)?;
            }
        }
        Ok(())
    }

    /// Removes the record of a dropped view, unless the removal was withdrawn
    /// since `cleanup` was read.
    pub(super) fn complete_view_cleanup(
        &self,
        cleanup: &PendingSchemaCleanup,
        view: &str,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_data_rw_tx_for(view)?;
        let key = Self::schema_cleanup_key(view, &cleanup.cleanup_id);
        if tx.get(&key).map_err(CassieError::from)?.is_none() {
            return Ok(());
        }
        tx.delete(Self::view_key(view)).map_err(CassieError::from)?;
        tx.delete(key).map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }
}
