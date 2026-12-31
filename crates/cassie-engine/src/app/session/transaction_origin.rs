//! Private implicit ownership over the existing session mutation stage.

#[cfg(test)]
#[path = "transaction_origin/tests.rs"]
mod tests;

use super::CassieSession;
use crate::sql::ast::TransactionModes;
use cassie_runtime::CassieError;

/// What an implicit transaction holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ImplicitScope {
    /// One statement, which may publish by itself.
    #[default]
    Statement,
    /// Every statement of one message or of one `DO` block.
    Block,
}

impl CassieSession {
    #[cfg(test)]
    #[doc(hidden)]
    pub fn begin_implicit_transaction(&self) -> Result<(), CassieError> {
        self.begin_implicit_transaction_for_operation(None)
    }

    #[doc(hidden)]
    pub fn begin_implicit_transaction_for_operation(
        &self,
        authority: Option<&super::FailureAuthority>,
    ) -> Result<(), CassieError> {
        self.begin_transaction_with_origin_for_operation(
            None,
            TransactionModes::default(),
            true,
            authority,
        )?;
        #[cfg(test)]
        tests::pause_after_implicit_origin_publication();
        Ok(())
    }

    #[doc(hidden)]
    #[must_use]
    pub fn is_implicit_transaction(&self) -> bool {
        self.transaction.lock().implicit
    }

    /// Observe idle or explicit transaction state for the optional pgwire
    /// COPY probe, without waiting for a transaction owner or a sealed commit.
    #[doc(hidden)]
    #[must_use]
    pub fn try_transaction_status_for_copy_probe(&self) -> Option<super::SessionTransactionStatus> {
        let transaction = self.transaction.try_lock()?;
        (!transaction.implicit && !transaction.sealed_for_commit).then_some(transaction.status)
    }

    /// Lets the open implicit transaction hold several statements, so that no
    /// schema statement in it publishes by itself.
    #[doc(hidden)]
    pub fn begin_implicit_block(&self) {
        self.transaction.lock().implicit_scope = ImplicitScope::Block;
    }

    /// Whether the open transaction holds one statement only.
    pub(crate) fn is_statement_transaction(&self) -> bool {
        let transaction = self.transaction.lock();
        transaction.implicit && transaction.implicit_scope == ImplicitScope::Statement
    }

    /// Whether a read in this implicit transaction sees exactly the committed
    /// state of its statement snapshot, as any other session's read would.
    pub(crate) fn implicit_read_is_shareable(&self) -> bool {
        !self.read_transaction_is_explicit() && self.implicit_transaction_publishes_nothing()
    }

    /// Whether this session's open implicit transaction would publish nothing
    /// at COMMIT: no staged row, catalog, private output, or conflict intent.
    /// Its COMMIT then only retires the transaction, so a read can commit on
    /// the statement's own worker before its result is written.
    #[doc(hidden)]
    #[must_use]
    pub fn implicit_transaction_publishes_nothing(&self) -> bool {
        Self::publishes_nothing_locked(&self.transaction.lock())
    }

    /// Whether COMMIT only resets this session's in-memory state, so that it
    /// waits for nothing: no write, no retained snapshot, no temporary table,
    /// and no worker that holds the transaction.
    #[doc(hidden)]
    #[must_use]
    pub fn implicit_commit_is_immediate(&self) -> bool {
        self.temporary.get().is_none_or(|tables| !tables.is_used())
            && self.transaction.try_lock().is_some_and(|transaction| {
                transaction.repeatable_read.is_none()
                    && transaction.isolation != Some(super::TransactionIsolation::RepeatableRead)
                    && Self::publishes_nothing_locked(&transaction)
            })
    }

    fn publishes_nothing_locked(transaction: &super::SessionTransactionState) -> bool {
        transaction.implicit
            && transaction.status == super::SessionTransactionStatus::InTransaction
            && !transaction.sealed_for_commit
            && transaction.savepoints.is_empty()
            && transaction.conflict_intents.is_empty()
            && transaction.private_outputs.is_none()
            && transaction
                .writes
                .iter()
                .all(|(_, changes)| changes.is_empty())
            && transaction
                .catalog_overlay
                .as_ref()
                .is_none_or(|catalog| transaction.catalog_base_version == Some(catalog.version()))
            && transaction.storage_overlay.lock().publishes_nothing()
    }
}
