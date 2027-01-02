//! The matched rows of a statement, as they were before it deleted any of them.

use std::mem::size_of;

use cassie_runtime::accounted::json::retained_bytes;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::mul;

use super::dml_missing_row::is_own_delete;
use super::dml_referential_actions::{delete_existing_row, DeleteOutcome, ReferentialScope};
use super::{check_timeout, row_id_from_batch_row, BatchRow, QueryError};

/// A matched row before the first delete of the statement.
#[derive(Default)]
enum Before {
    /// Something else had already deleted it.
    #[default]
    Gone,
    Present,
    /// With the payload that `RETURNING` shows.
    Row(serde_json::Value),
}

/// Where the foreign keys of a table lead back to it, the delete of one matched
/// row can delete or change another one. `PostgreSQL` runs those actions after
/// the statement, so that the other row still counts as it was. For any other
/// table this keeps nothing.
pub(super) struct RowsBefore {
    rows: Vec<Before>,
    _memory: Option<QueryMemoryReservation>,
}

impl RowsBefore {
    /// Reads `matched`, rows of `table`. Keeps their payloads if `returned`.
    pub(super) fn read(
        scope: &ReferentialScope<'_>,
        table: &str,
        matched: &[BatchRow],
        returned: bool,
    ) -> Result<Self, QueryError> {
        if matched.is_empty() || !references_itself(&scope.cassie.catalog, table) {
            return Ok(Self {
                rows: Vec::new(),
                _memory: None,
            });
        }
        let mut memory = scope
            .controls
            .reserve_query_memory(mul(matched.len(), size_of::<Before>())?)?;
        let mut rows = Vec::with_capacity(matched.len());
        for row in matched {
            check_timeout(scope.controls)?;
            let row_id = row_id_from_batch_row(row)?;
            let stored = scope
                .cassie
                .get_document_for_session(scope.session, table, &row_id)
                .map_err(QueryError::from)?;
            rows.push(match stored {
                None => Before::Gone,
                Some(_) if !returned => Before::Present,
                Some(row) => {
                    memory.try_grow(retained_bytes(&row.payload)?)?;
                    Before::Row(row.payload)
                }
            });
        }
        Ok(Self {
            rows,
            _memory: Some(memory),
        })
    }

    /// Deletes the matched row `index` with its referential actions, unless the
    /// statement has cascaded to it. Returns the payload it had, which is null
    /// if it was not read and is gone, or `None` if the statement did not find
    /// the row.
    pub(super) fn delete(
        &mut self,
        scope: &ReferentialScope<'_>,
        table: &str,
        (index, row_id): (usize, &str),
    ) -> Result<Option<serde_json::Value>, QueryError> {
        let before = self
            .rows
            .get_mut(index)
            .map_or(Before::Gone, std::mem::take);
        let current = scope
            .cassie
            .get_document_for_session(scope.session, table, row_id)
            .map_err(QueryError::from)?;
        let Some(current) = current else {
            return Ok(match before {
                Before::Present if is_own_delete(scope.session, row_id, table) => {
                    Some(serde_json::Value::Null)
                }
                Before::Row(payload) if is_own_delete(scope.session, row_id, table) => {
                    Some(payload)
                }
                _ => None,
            });
        };
        match delete_existing_row(scope, table, row_id, &current.payload)? {
            DeleteOutcome::Deleted(true) => Ok(Some(match before {
                Before::Row(payload) => payload,
                Before::Gone | Before::Present => current.payload,
            })),
            DeleteOutcome::Deleted(false) => Ok(None),
            DeleteOutcome::Restricted(error) => Err(error),
        }
    }
}

/// Whether the foreign keys of `table` lead back to it, through other tables
/// or directly.
pub(super) fn references_itself(catalog: &crate::catalog::Catalog, table: &str) -> bool {
    let mut reached: Vec<String> = Vec::new();
    let mut pending = vec![table.to_owned()];
    while let Some(next) = pending.pop() {
        for parent in catalog
            .get_constraints(&next)
            .into_iter()
            .filter_map(|constraint| constraint.references_table)
        {
            if crate::catalog::name_matches(&parent, table) {
                return true;
            }
            if !reached
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&parent))
            {
                reached.push(parent.clone());
                pending.push(parent);
            }
        }
    }
    false
}
