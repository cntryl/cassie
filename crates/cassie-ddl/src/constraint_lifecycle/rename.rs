//! New names for the constraints of a table.

use cassie_core::catalog::scope::canonical_identifier_component;
use cassie_sql::declarations::{generated_constraint_name, FieldConstraint};

use super::{primary_key_index_name, ConstraintKind, ConstraintNameMatcher};

/// Why a constraint keeps its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintRenameError {
    /// The table has no constraint of that name.
    Missing,
    /// A constraint of the table has the new name already.
    Taken,
}

/// The name of the index of the key or UNIQUE constraint that `table` lists as
/// `name`. There need not be such an index: a UNIQUE on a primary key column
/// that `CREATE TABLE` declares has none.
#[must_use]
pub fn constraint_index_name<A>(
    table: &str,
    constraints: &[FieldConstraint<A>],
    name: &str,
) -> Option<String> {
    let names = ConstraintNameMatcher::of_existing(table, constraints, name)?;
    constraints.iter().find_map(|constraint| {
        [ConstraintKind::PrimaryKey, ConstraintKind::Unique]
            .into_iter()
            .find(|kind| names.is_name_of(*kind, constraint))
            .and_then(|kind| index_name(table, constraint, kind))
            .map(|name| canonical_identifier_component(&name))
    })
}

/// Renames the constraint that `table` lists as `from`.
///
/// # Errors
/// Returns why the constraint keeps its name.
pub fn rename_constraint<A>(
    table: &str,
    constraints: &mut [FieldConstraint<A>],
    from: &str,
    to: &str,
) -> Result<(), ConstraintRenameError> {
    let names = ConstraintNameMatcher::of_existing(table, constraints, from)
        .unwrap_or_else(|| ConstraintNameMatcher::exact(table, from));
    let kind = ConstraintKind::ALL.into_iter().find(|kind| {
        constraints
            .iter()
            .any(|constraint| names.is_name_of(*kind, constraint))
    });
    let Some(kind) = kind else {
        return Err(ConstraintRenameError::Missing);
    };
    if from == to {
        return Err(ConstraintRenameError::Taken);
    }
    rename_kind(table, constraints, kind, to, |constraint| {
        names.is_name_of(kind, constraint)
    })
}

/// Renames the key or UNIQUE constraint of `table` that `index` backs. Returns
/// whether there is one.
///
/// # Errors
/// Returns that another constraint of the table has the new name already.
pub fn rename_constraint_of_index<A>(
    table: &str,
    constraints: &mut [FieldConstraint<A>],
    index: &str,
    to: &str,
) -> Result<bool, ConstraintRenameError> {
    let backs = |kind, constraint: &FieldConstraint<A>| {
        index_name(table, constraint, kind).is_some_and(|name| name == index)
    };
    let kind = [ConstraintKind::PrimaryKey, ConstraintKind::Unique]
        .into_iter()
        .find(|kind| {
            constraints
                .iter()
                .any(|constraint| backs(*kind, constraint))
        });
    let Some(kind) = kind else {
        return Ok(false);
    };
    rename_kind(table, constraints, kind, to, |constraint| {
        backs(kind, constraint)
    })?;
    Ok(true)
}

/// Gives the rule `kind` of the records that `is_renamed` accepts the name `to`.
fn rename_kind<A>(
    table: &str,
    constraints: &mut [FieldConstraint<A>],
    kind: ConstraintKind,
    to: &str,
    is_renamed: impl Fn(&FieldConstraint<A>) -> bool,
) -> Result<(), ConstraintRenameError> {
    let next = ConstraintNameMatcher::exact(table, to);
    let taken = constraints.iter().any(|constraint| {
        ConstraintKind::ALL
            .into_iter()
            .filter(|other| *other != kind || !is_renamed(constraint))
            .any(|other| next.is_name_of(other, constraint))
    });
    if taken {
        return Err(ConstraintRenameError::Taken);
    }
    for constraint in constraints
        .iter_mut()
        .filter(|constraint| is_renamed(constraint))
    {
        let name = match kind {
            ConstraintKind::PrimaryKey => &mut constraint.primary_key_name,
            ConstraintKind::Unique => &mut constraint.unique_name,
            ConstraintKind::Check => &mut constraint.check_name,
            ConstraintKind::ForeignKey => &mut constraint.foreign_key_name,
            ConstraintKind::NotNull => &mut constraint.not_null_name,
        };
        *name = Some(to.to_owned());
    }
    Ok(())
}

/// The name of the index that backs the key or UNIQUE rule of `constraint`.
fn index_name<A>(
    table: &str,
    constraint: &FieldConstraint<A>,
    kind: ConstraintKind,
) -> Option<String> {
    match kind {
        ConstraintKind::PrimaryKey => constraint
            .primary_key
            .then(|| primary_key_index_name(table, constraint)),
        ConstraintKind::Unique => constraint.unique.then(|| {
            constraint
                .unique_name
                .clone()
                .unwrap_or_else(|| generated_constraint_name(table, &constraint.field, "UNIQUE"))
        }),
        ConstraintKind::Check | ConstraintKind::ForeignKey | ConstraintKind::NotNull => None,
    }
}

#[cfg(test)]
#[path = "rename_tests.rs"]
mod tests;
