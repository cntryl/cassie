//! Pure `INSERT ... ON CONFLICT` row-disposition rules.

use std::collections::HashSet;
use std::hash::BuildHasher;

use cassie_sql::ast::InsertConflictAction;

/// The action the engine should perform after a conflict lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertConflictDecision<'a> {
    /// No conflicting row was found; perform the proposed insert.
    Insert,
    /// The conflict should not affect a row.
    DoNothing,
    /// Apply the action to the identified existing row.
    DoUpdate(&'a str),
    /// Preserve the unique violation because the requested arbiter was not resolved.
    PropagateUniqueViolation,
}

/// A conflict decision failed before the engine performed any mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictDecisionError {
    /// One `INSERT ... ON CONFLICT DO UPDATE` would update a row twice.
    CardinalityViolation,
    /// A row conflict was reported without an `ON CONFLICT` action.
    ConflictWithoutClause,
}

/// Decide whether an INSERT conflict inserts, skips, updates, or preserves a
/// unique violation that the engine could not resolve to the requested arbiter.
///
/// `has_target_fields` intentionally mirrors the current engine boundary: its
/// unresolved untargeted `DO NOTHING` path skips any unique conflict, even when
/// the conflicting row cannot be found through an expression index.
///
/// # Errors
/// Returns [`ConflictDecisionError::CardinalityViolation`] when the conflicting
/// row was already updated by this INSERT, or
/// [`ConflictDecisionError::ConflictWithoutClause`] for a row conflict without
/// an action.
pub fn decide_insert_conflict<'a, A, S: BuildHasher>(
    action: Option<&InsertConflictAction<A>>,
    has_target_fields: bool,
    conflict_row_id: Option<&'a str>,
    unique_violation: bool,
    affected_row_ids: &HashSet<String, S>,
) -> Result<InsertConflictDecision<'a>, ConflictDecisionError> {
    if let Some(conflict_row_id) = conflict_row_id {
        return match action {
            None => Err(ConflictDecisionError::ConflictWithoutClause),
            Some(InsertConflictAction::DoNothing) => Ok(InsertConflictDecision::DoNothing),
            Some(InsertConflictAction::DoUpdate { .. }) => {
                reject_second_conflict_update(conflict_row_id, affected_row_ids)?;
                Ok(InsertConflictDecision::DoUpdate(conflict_row_id))
            }
        };
    }

    if unique_violation {
        return match action {
            Some(InsertConflictAction::DoNothing) if !has_target_fields => {
                Ok(InsertConflictDecision::DoNothing)
            }
            _ => Ok(InsertConflictDecision::PropagateUniqueViolation),
        };
    }

    Ok(InsertConflictDecision::Insert)
}

/// Reject a second `DO UPDATE` of the same target row within one INSERT.
///
/// # Errors
/// Returns [`ConflictDecisionError::CardinalityViolation`] when that row is
/// already in `affected_row_ids`.
pub fn reject_second_conflict_update<S: BuildHasher>(
    conflict_row_id: &str,
    affected_row_ids: &HashSet<String, S>,
) -> Result<(), ConflictDecisionError> {
    if affected_row_ids.contains(conflict_row_id) {
        return Err(ConflictDecisionError::CardinalityViolation);
    }
    Ok(())
}
