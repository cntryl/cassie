//! INSERT identity generation, typed payloads and conflict decisions.

mod conflict;
mod insert_payload;
pub mod insert_source;
pub mod write;

pub use conflict::{
    decide_insert_conflict, reject_second_conflict_update, ConflictDecisionError,
    InsertConflictDecision,
};
pub use insert_payload::{
    build_excluded_arguments, build_insert_payload, InsertValue, InsertValueKind,
};

use cassie_core::catalog::{declarations::IdentityGeneration, sequence::SequenceError};
use cassie_sql::ast::InsertOverriding;

#[cfg(test)]
mod tests;

/// What gives a column its values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnGeneration {
    Identity(IdentityGeneration),
    /// `GENERATED ALWAYS AS (...)`, which no `OVERRIDING` clause replaces.
    Expression,
}

/// Apply identity generation rules to a batch before computing defaults.
///
/// # Errors
/// Reports SQLSTATE 428C9 for an explicit value in an always-generated column.
pub fn apply_identity_policy<F, T>(
    overriding: Option<InsertOverriding>,
    fields: Vec<F>,
    rows: Vec<Vec<T>>,
    generation: impl Fn(&F) -> Option<ColumnGeneration>,
    name: impl Fn(&F) -> &str,
    is_default: impl Fn(&T) -> bool,
) -> Result<(Vec<F>, Vec<Vec<T>>), SequenceError> {
    let mut discarded = Vec::new();
    for (index, field) in fields.iter().enumerate() {
        match (generation(field), overriding) {
            (Some(ColumnGeneration::Identity(_)), Some(InsertOverriding::User)) => {
                discarded.push(index);
            }
            (Some(ColumnGeneration::Identity(IdentityGeneration::Always)), None)
            | (Some(ColumnGeneration::Expression), _)
                if rows.is_empty()
                    || rows
                        .iter()
                        .any(|row| row.get(index).is_none_or(|cell| !is_default(cell))) =>
            {
                return Err(SequenceError {
                    sqlstate: "428C9",
                    message: format!(
                        "cannot insert a non-DEFAULT value into column \"{}\"",
                        name(field)
                    ),
                });
            }
            _ => {}
        }
    }
    if discarded.is_empty() {
        return Ok((fields, rows));
    }
    let keep = |index: &usize| !discarded.contains(index);
    let fields = fields
        .into_iter()
        .enumerate()
        .filter(|(index, _)| keep(index))
        .map(|(_, field)| field)
        .collect();
    let rows = rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .enumerate()
                .filter(|(index, _)| keep(index))
                .map(|(_, value)| value)
                .collect()
        })
        .collect();
    Ok((fields, rows))
}
