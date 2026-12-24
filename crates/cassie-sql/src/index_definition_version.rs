//! Which scalar indexes compute their keys from the typed values of a row.

use crate::ast::{BinaryOp, Expr};
use crate::catalog::declarations::IndexKind;
use crate::catalog_declarations::IndexMeta;
use crate::types::extended::TypedOperator;
use crate::types::DataType;

impl IndexMeta {
    /// The semantics version of an index with an expression or a condition.
    ///
    /// Such an index computes both from the values a query sees, and neither
    /// depends on a session. An earlier version did not have that guarantee.
    pub const EVALUATED_VERSION: u32 = 2;

    /// The semantics version of an evaluated index with `concat`, `||`, `@>`,
    /// `<@` or `&&`.
    ///
    /// Version 2 wrote a boolean, a float and a `jsonb` document as another
    /// text, and did not find a number of another scale in an array. An index
    /// of that version with one of these can hold other keys than a query
    /// computes now. Every other index of version 2 is current.
    pub const REVISED_VALUES_VERSION: u32 = 3;

    /// Whether the index evaluates an expression or a condition for each row.
    #[must_use]
    pub fn is_evaluated(&self) -> bool {
        self.kind == IndexKind::Scalar && (!self.expressions.is_empty() || self.predicate.is_some())
    }

    /// Whether the entries of the index could disagree with the values a query
    /// sees. Nothing reads or maintains such an index until it is rebuilt.
    #[must_use]
    pub fn is_outdated(&self) -> bool {
        self.is_evaluated()
            && (self.definition_semantics_version < Self::EVALUATED_VERSION
                || (self.definition_semantics_version < Self::REVISED_VALUES_VERSION
                    && self.computes_revised_values()))
    }

    /// The version that a new index with this definition gets.
    #[must_use]
    pub fn current_definition_version(&self) -> u32 {
        if self.is_evaluated() {
            if self.computes_revised_values() {
                Self::REVISED_VALUES_VERSION
            } else {
                Self::EVALUATED_VERSION
            }
        } else {
            1
        }
    }

    /// Whether the index computes a value that version 2 computed otherwise.
    fn computes_revised_values(&self) -> bool {
        self.expressions
            .iter()
            .chain(&self.predicate)
            .filter(|stored| may_compute_revised_value(stored))
            .any(|stored| {
                serde_json::from_str::<Expr>(stored).is_ok_and(|expression| {
                    expression.any_descendant_or_self(&mut computes_revised_value)
                })
            })
    }
}

/// Whether the stored text of an expression names `concat` or one of the
/// operators. No other expression is decoded each time that a write asks about
/// its index.
fn may_compute_revised_value(stored: &str) -> bool {
    stored.contains("Contain")
        || stored.contains("Overlap")
        || stored
            .as_bytes()
            .windows("concat".len())
            .any(|window| window.eq_ignore_ascii_case(b"concat"))
}

/// Whether `expression` itself computes such a value.
fn computes_revised_value(expression: &Expr) -> bool {
    match expression {
        Expr::Function(call) => call
            .name
            .rsplit('.')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("concat")),
        Expr::Binary { left, op, right } => match op {
            BinaryOp::Concat => true,
            BinaryOp::Typed { operator } => match operator {
                TypedOperator::Concat => true,
                TypedOperator::ContainsOrEqual
                | TypedOperator::ContainedOrEqual
                | TypedOperator::Overlap => !is_scalar_constant(left) && !is_scalar_constant(right),
                _ => false,
            },
            _ => false,
        },
        _ => false,
    }
}

/// A cast to a type that is not an array. Beside one, `@>`, `<@` and `&&`
/// compare documents, networks or ranges, whose answers are the same.
fn is_scalar_constant(expression: &Expr) -> bool {
    matches!(
        expression,
        Expr::Cast { data_type, .. } if !matches!(data_type.flattened(), DataType::Array(_))
    )
}

#[cfg(test)]
#[path = "index_definition_version_tests.rs"]
mod tests;
