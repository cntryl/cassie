//! Which scalar indexes compute their keys from the typed values of a row.

use crate::catalog::declarations::IndexKind;
use crate::catalog_declarations::IndexMeta;

impl IndexMeta {
    /// The semantics version of an index with an expression or a condition.
    ///
    /// Such an index computes both from the values a query sees, and neither
    /// depends on a session. An earlier version did not have that guarantee.
    pub const EVALUATED_VERSION: u32 = 2;

    /// Whether the index evaluates an expression or a condition for each row.
    #[must_use]
    pub fn is_evaluated(&self) -> bool {
        self.kind == IndexKind::Scalar && (!self.expressions.is_empty() || self.predicate.is_some())
    }

    /// Whether the entries of the index could disagree with the values a query
    /// sees. Nothing reads or maintains such an index until it is rebuilt.
    #[must_use]
    pub fn is_outdated(&self) -> bool {
        self.is_evaluated() && self.definition_semantics_version < Self::EVALUATED_VERSION
    }

    /// The version that a new index with this definition gets.
    #[must_use]
    pub fn current_definition_version(&self) -> u32 {
        if self.is_evaluated() {
            Self::EVALUATED_VERSION
        } else {
            1
        }
    }
}

#[cfg(test)]
#[path = "index_definition_version_tests.rs"]
mod tests;
