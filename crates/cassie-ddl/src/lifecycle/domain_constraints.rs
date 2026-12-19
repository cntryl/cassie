//! Named CHECK constraints of a domain: lookup, removal and renaming (`ALTER DOMAIN`).

use cassie_core::catalog::domain_type::DomainTypeMeta;
use cassie_runtime::{CassieError, DiagnosticError};

/// `42704` for a constraint name that the domain does not hold.
#[must_use]
pub fn missing_constraint(domain: &str, name: &str) -> CassieError {
    CassieError::from(DiagnosticError::new(
        "42704",
        format!("constraint \"{name}\" of domain \"{domain}\" does not exist"),
    ))
}

/// Removes the CHECK constraint `name` from `updated`.
///
/// Returns `Ok(true)` when a constraint was removed and `Ok(false)` when it was
/// absent and `if_exists` allows that.
///
/// # Errors
///
/// Returns `42704` when the constraint is absent and `if_exists` is false.
pub fn drop_constraint(
    updated: &mut DomainTypeMeta,
    name: &str,
    if_exists: bool,
) -> Result<bool, CassieError> {
    match updated.checks.iter().position(|check| check.name == name) {
        Some(position) => {
            updated.checks.remove(position);
            Ok(true)
        }
        None if if_exists => Ok(false),
        None => Err(missing_constraint(&updated.local_name(), name)),
    }
}

/// Renames the CHECK constraint `from` of `updated` to `to`.
///
/// # Errors
///
/// Returns `42710` when `to` already names a constraint, and `42704` when
/// `from` does not.
pub fn rename_constraint(
    updated: &mut DomainTypeMeta,
    from: &str,
    to: &str,
) -> Result<(), CassieError> {
    let local = updated.local_name();
    if updated.checks.iter().any(|check| check.name == to) {
        return Err(CassieError::from(DiagnosticError::new(
            "42710",
            format!("constraint \"{to}\" for domain \"{local}\" already exists"),
        )));
    }
    let Some(check) = updated.checks.iter_mut().find(|check| check.name == from) else {
        return Err(missing_constraint(&local, from));
    };
    to.clone_into(&mut check.name);
    Ok(())
}
