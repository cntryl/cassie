//! Names that older versions stored, which `PostgreSQL` names otherwise.

use cassie_core::catalog::scope::local_name;
use cassie_sql::declarations::FieldConstraint;

/// The stored name of the primary key that `requested`, the name `PostgreSQL`
/// gives it, stands for. Older versions stored an unnamed key as
/// `<table>_<column>_primary_key`. `None` when `requested` is another name or
/// some constraint has it.
pub(super) fn primary_key_stored_as<A>(
    table: &str,
    constraints: &[FieldConstraint<A>],
    requested: &str,
) -> Option<String> {
    let relation = local_name(table);
    if requested != format!("{relation}_pkey")
        || constraints
            .iter()
            .any(|constraint| constraint.holds_name(table, requested))
    {
        return None;
    }
    constraints
        .iter()
        .filter(|constraint| constraint.primary_key)
        .find_map(|constraint| {
            let older = format!("{relation}_{}_primary_key", constraint.field);
            constraint
                .primary_key_name
                .clone()
                .filter(|stored| stored.eq_ignore_ascii_case(&older))
        })
}
