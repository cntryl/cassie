//! CTE declarations and bound Cte sources already carry resolved identifier data.

use crate::ast::IdentifierPath;

/// Only an unbound, unqualified collection can name a visible CTE. Do not parse
/// a declaration or bound Cte String here: embedded dots and quotes are data.
#[must_use]
pub fn reference_name(path: &IdentifierPath) -> Option<&str> {
    match path.components() {
        [component] => Some(component.value()),
        _ => None,
    }
}

/// Encodes resolved data for existing SQL-text qualification interfaces. This
/// rendering is never a namespace key or producer identity.
#[must_use]
pub fn qualifier(name: &str) -> String {
    cassie_catalog::catalog::canonical_identifier_component(name)
}

/// Existing row lookup folds qualifier case, while preserving one component.
#[must_use]
pub fn folded_qualifier(name: &str) -> String {
    cassie_catalog::catalog::canonical_identifier_component(&name.to_ascii_lowercase())
}
