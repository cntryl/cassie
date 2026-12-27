//! How the constraint views describe a foreign key.

use super::{Catalog, FieldConstraint, ForeignKeyTiming, IndexKind};
use crate::catalog::IndexMeta;
use crate::sql::ColumnIdentifierPath;

/// The referencing columns, in the order of the key.
pub(super) fn fields(constraint: &FieldConstraint) -> Vec<&str> {
    let columns = constraint.foreign_key_columns().into_iter();
    columns.map(|(field, _)| field).collect()
}

/// The referenced columns, in the order of the key.
pub(super) fn targets(constraint: &FieldConstraint) -> Vec<&str> {
    let columns = constraint.foreign_key_columns().into_iter();
    columns.map(|(_, target)| target).collect()
}

/// What `pg_get_constraintdef` writes after the referenced columns: the actions
/// other than `NO ACTION`, the timing and `NOT VALID`.
pub(super) fn clauses(constraint: &FieldConstraint) -> String {
    let mut clauses = String::new();
    for (event, action) in [
        ("UPDATE", &constraint.foreign_key_on_update),
        ("DELETE", &constraint.foreign_key_on_delete),
    ] {
        let action = action
            .as_deref()
            .filter(|action| !action.eq_ignore_ascii_case("NO ACTION"));
        if let Some(action) = action {
            clauses.extend([" ON ", event, " ", action]);
        }
    }
    clauses.push_str(match constraint.foreign_key_timing() {
        ForeignKeyTiming::NotDeferrable => "",
        ForeignKeyTiming::Deferrable => " DEFERRABLE",
        ForeignKeyTiming::InitiallyDeferred => " DEFERRABLE INITIALLY DEFERRED",
    });
    if constraint.foreign_key_not_valid() {
        clauses.push_str(" NOT VALID");
    }
    clauses
}

/// The unique index that a key over several columns refers to.
pub(super) fn referenced_index(
    catalog: &Catalog,
    table: &str,
    constraint: &FieldConstraint,
) -> Option<IndexMeta> {
    let targets = targets(constraint);
    catalog.list_indexes(table).into_iter().find(|index| {
        let columns = index.normalized_fields();
        index.unique
            && index.kind == IndexKind::Scalar
            && index.predicate.is_none()
            && index.expressions.is_empty()
            && columns.len() == targets.len()
            && columns.iter().all(|column| {
                targets
                    .iter()
                    .any(|target| ColumnIdentifierPath::same_stored_field(target, column))
            })
    })
}

/// The columns of the unique index that `constraint` refers to. Empty for a key
/// over one column.
pub(super) fn index_columns(catalog: &Catalog, constraint: &FieldConstraint) -> Vec<String> {
    constraint
        .references_table
        .as_deref()
        .filter(|_| constraint.is_composite_foreign_key())
        .and_then(|table| referenced_index(catalog, table, constraint))
        .map_or_else(Vec::new, |index| index.normalized_fields())
}

/// Where the referenced column `target` is in the key with the columns `index`.
pub(super) fn position(index: &[String], target: &str) -> Option<u32> {
    if index.is_empty() {
        return Some(1);
    }
    let at = index
        .iter()
        .position(|column| ColumnIdentifierPath::same_stored_field(column, target))?;
    u32::try_from(at + 1).ok()
}

/// `name`, unless it is a unique index that belongs to no constraint of `table`.
pub(super) fn constraint_of_index(catalog: &Catalog, table: &str, name: String) -> String {
    let is_index_only = catalog.get_index(table, &name).is_some()
        && !catalog
            .get_constraints(table)
            .iter()
            .any(|constraint| constraint.holds_name(table, &crate::catalog::local_name(&name)));
    if is_index_only {
        String::new()
    } else {
        name
    }
}
