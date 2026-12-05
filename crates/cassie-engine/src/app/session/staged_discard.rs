//! Discarding a dropped or truncated relation's staged row changes.

use super::{CassieError, CassieSession, SessionTransactionStatus};

impl CassieSession {
    /// Savepoints retain their original rows after the active relation changes.
    pub(crate) fn discard_staged_writes_for_relation(
        &self,
        collection: &str,
    ) -> Result<(), CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        if transaction.status != SessionTransactionStatus::InTransaction {
            return Ok(());
        }
        super::write_memory::discard_collection(&mut transaction.writes, collection)?;
        transaction
            .conflict_intents
            .retain(|intent| !crate::catalog::name_matches(&intent.schema.collection, collection));
        Ok(())
    }
}
