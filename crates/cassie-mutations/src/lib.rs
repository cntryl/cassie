//! Identity column rules for `INSERT`: `GENERATED ALWAYS` rejects explicit
//! values unless `OVERRIDING SYSTEM VALUE`, and `OVERRIDING USER VALUE`
//! discards explicit identity values so the sequence supplies them.
use cassie_core::catalog::{declarations::IdentityGeneration, sequence::SequenceError};
use cassie_sql::ast::InsertOverriding;

#[cfg(test)]
mod tests;

/// Apply identity generation rules to a batch before computing defaults.
///
/// # Errors
/// Reports SQLSTATE 428C9 for an explicit value in an always-generated column.
pub fn apply_identity_policy<F, T>(
    overriding: Option<InsertOverriding>,
    fields: Vec<F>,
    rows: Vec<Vec<T>>,
    identity: impl Fn(&F) -> Option<IdentityGeneration>,
    name: impl Fn(&F) -> &str,
    is_default: impl Fn(&T) -> bool,
) -> Result<(Vec<F>, Vec<Vec<T>>), SequenceError> {
    let mut discarded = Vec::new();
    for (index, field) in fields.iter().enumerate() {
        match (identity(field), overriding) {
            (Some(_), Some(InsertOverriding::User)) => discarded.push(index),
            (Some(IdentityGeneration::Always), None)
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
