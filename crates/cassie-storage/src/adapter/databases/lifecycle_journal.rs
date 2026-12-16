//! Startup-recovery journal for database family creation and retirement.

use super::{key_encoding, CassieError, DatabaseLifecycleRecord, Midge};
use crate::adapter::AdapterTransaction;

impl Midge {
    /// Memory storage has no startup to replay this journal into. Its families
    /// also keep every distinct key they have held, so a per-operation record
    /// there would outlive the database it describes (#1910).
    fn journals_database_lifecycle(&self) -> bool {
        !self.uses_memory_storage()
    }

    pub(super) fn journal_lifecycle(
        &self,
        tx: &mut AdapterTransaction,
        record: &DatabaseLifecycleRecord,
    ) -> Result<(), CassieError> {
        if self.journals_database_lifecycle() {
            Self::write_lifecycle_record(tx, record)?;
        }
        Ok(())
    }

    /// Deleting an absent key still writes a tombstone, so memory storage skips it.
    pub(super) fn clear_lifecycle_journal(
        &self,
        tx: &mut AdapterTransaction,
        operation_id: &str,
    ) -> Result<(), CassieError> {
        if self.journals_database_lifecycle() {
            Self::delete_lifecycle_record(tx, operation_id)?;
        }
        Ok(())
    }

    pub(super) fn write_lifecycle_record(
        tx: &mut AdapterTransaction,
        record: &DatabaseLifecycleRecord,
    ) -> Result<(), CassieError> {
        let value =
            serde_json::to_vec(record).map_err(|error| CassieError::Parse(error.to_string()))?;
        tx.put(
            key_encoding::database_lifecycle_key(&record.operation_id),
            value,
            None,
        )
        .map_err(CassieError::from)?;
        Ok(())
    }

    pub(super) fn delete_lifecycle_record(
        tx: &mut AdapterTransaction,
        operation_id: &str,
    ) -> Result<(), CassieError> {
        tx.delete(key_encoding::database_lifecycle_key(operation_id))
            .map_err(CassieError::from)?;
        Ok(())
    }
}
