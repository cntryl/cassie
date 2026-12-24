//! COMMIT publishes staged rows only into the table they were staged for (#2011).

use super::repeatable_write::CatalogCommitGuard;
use super::{Cassie, CassieError, CassieSession, TransactionErrorKind};
use cassie_runtime::controls::QueryExecutionControls;

impl Cassie {
    /// Takes the catalog guard that COMMIT publishes under and refuses rows
    /// whose table is no longer the one they were staged for.
    ///
    /// `publishes_catalog` asks for the exclusive guard. Any other change to
    /// storage takes the shared one, so that no schema change publishes between
    /// this check and the end of COMMIT. Only a commit without changes needs
    /// neither.
    pub(super) fn guard_commit_catalog<'a>(
        &'a self,
        session: &CassieSession,
        publishes_catalog: bool,
        changes_storage: bool,
        held: Option<parking_lot::RecursiveRwLockWriteGuard<'a, ()>>,
        controls: &QueryExecutionControls,
    ) -> Result<Option<CatalogCommitGuard<'a>>, CassieError> {
        let shared = changes_storage
            || session.is_repeatable_read_write()
            || !session.transaction_write_snapshot().is_empty();
        let guard = self.acquire_commit_catalog_guard(publishes_catalog, shared, held, controls)?;
        // The write gates are chosen by table name, so check the names first.
        self.check_staged_targets(session)
            .inspect_err(|_| session.mark_transaction_failed())?;
        Ok(guard)
    }

    /// Refuses the commit when another session altered, replaced or truncated a
    /// table after this transaction staged rows for it. The caller repeats the
    /// check under the tables' write gates, which order it with an autocommit
    /// `TRUNCATE`.
    pub(super) fn check_staged_targets(&self, session: &CassieSession) -> Result<(), CassieError> {
        let writes = session.transaction_write_snapshot();
        let changed = writes
            .values()
            .filter_map(|rows| rows.published_target())
            .find(|target| !target.is_current(&self.publication_catalog, &self.midge));
        let Some(target) = changed else {
            return Ok(());
        };
        Err(CassieError::Transaction {
            kind: TransactionErrorKind::SerializationFailure,
            message: format!(
                "could not serialize access due to concurrent change of \"{}\": \
                 it was altered, replaced or truncated after this transaction wrote to it",
                crate::catalog::local_name(target.table())
            ),
        })
    }
}
