//! Edits of one column's constraint record inside a table's constraint set.

use cassie_sql::column_identifier::ColumnIdentifierPath;
use cassie_sql::declarations::FieldConstraint;

/// Whether `constraint` still carries any clause, so it must stay in the set.
#[must_use]
pub fn is_populated<A>(constraint: &FieldConstraint<A>) -> bool {
    constraint.primary_key
        || constraint.unique
        || constraint.not_null
        || constraint.default_value.is_some()
        || constraint.default_expression.is_some()
        || constraint.default_sequence.is_some()
        || constraint.check.is_some()
        || constraint.generated.is_some()
        || constraint.references_table.is_some()
        || constraint.identity.is_some()
        || constraint.storage.is_some()
        || constraint.compression.is_some()
}

/// Applies `mutate` to the constraint record of `field` in `constraints`.
///
/// A record that no longer carries any clause is removed; a missing record is
/// created from `FieldConstraint::new(field)` and kept only when `mutate` populates it.
pub fn mutate_field_constraint<A: Clone>(
    constraints: &mut Vec<FieldConstraint<A>>,
    field: &str,
    mutate: impl FnOnce(&mut FieldConstraint<A>),
) {
    let position = constraints
        .iter()
        .position(|constraint| ColumnIdentifierPath::same_stored_field(&constraint.field, field));
    let mut constraint = position
        .and_then(|position| constraints.get(position).cloned())
        .unwrap_or_else(|| FieldConstraint::new(field));
    mutate(&mut constraint);

    if let Some(position) = position {
        if is_populated(&constraint) {
            constraints[position] = constraint;
        } else {
            constraints.remove(position);
        }
    } else if is_populated(&constraint) {
        constraints.push(constraint);
    }
}
