//! Rows that a statement matched but that are no longer current, or that it has
//! already changed.
use super::{row_id_ref_from_batch_row, BatchRow, CassieSession, QueryError};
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

/// Whether this query may change the row, which an earlier query of the same
/// statement has not changed.
pub(super) fn claim_row(
    session: Option<&CassieSession>,
    table: &str,
    row_id: &str,
) -> Result<bool, QueryError> {
    session.map_or(Ok(true), |session| {
        Ok(session.claim_statement_row(table, row_id)?)
    })
}

/// The rows of `rows` that [`claim_row`] lets this query change.
pub(super) fn claim_rows(
    session: Option<&CassieSession>,
    table: &str,
    mut rows: Vec<BatchRow>,
) -> Result<Vec<BatchRow>, QueryError> {
    if !session.is_some_and(CassieSession::tracks_statement_rows) {
        return Ok(rows);
    }
    let mut failure = None;
    rows.retain(|row| {
        if failure.is_some() {
            return false;
        }
        match row_id_ref_from_batch_row(row).and_then(|id| claim_row(session, table, id)) {
            Ok(keep) => keep,
            Err(error) => {
                failure = Some(error);
                false
            }
        }
    });
    failure.map_or(Ok(rows), Err)
}
