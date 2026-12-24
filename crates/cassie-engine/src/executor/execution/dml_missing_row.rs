//! Rows that a statement matched but that are no longer current.
use super::{CassieSession, QueryError};
use crate::app::TransactionRowChange;
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;

/// A row matched through the statement view that is absent from current
/// storage was removed by another committer. Under a retained REPEATABLE READ
/// owner that is a serialization failure; otherwise it stays an execution error.
pub(super) fn missing_row_error(
    session: Option<&CassieSession>,
    row_id: &str,
    table: &str,
) -> QueryError {
    if session.is_some_and(CassieSession::is_repeatable_read_write) {
        return QueryError::from(CassieError::Transaction {
            kind: TransactionErrorKind::SerializationFailure,
            message: format!(
                "could not serialize access due to concurrent delete of row '{row_id}' in '{table}'"
            ),
        });
    }
    QueryError::General(format!("row '{row_id}' was not found in '{table}'"))
}

/// Whether this transaction deleted the row itself, as a referential action or
/// another part of the same statement can.
pub(super) fn is_own_delete(session: Option<&CassieSession>, row_id: &str, table: &str) -> bool {
    session.is_some_and(|session| {
        matches!(
            session.document_change(table, row_id),
            Some(TransactionRowChange::Delete)
        )
    })
}

/// Lets a joined write skip a row that is absent from current storage. Under a
/// retained REPEATABLE READ owner only the transaction's own delete is skipped.
pub(super) fn check_skipped_row(
    session: Option<&CassieSession>,
    row_id: &str,
    table: &str,
) -> Result<(), QueryError> {
    if session.is_some_and(CassieSession::is_repeatable_read_write)
        && !is_own_delete(session, row_id, table)
    {
        return Err(missing_row_error(session, row_id, table));
    }
    Ok(())
}
