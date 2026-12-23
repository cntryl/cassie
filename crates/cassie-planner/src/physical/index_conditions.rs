//! The conditions of a filter that a scan of one scalar index can apply.
//!
//! A reader that checks its whole filter on every row it fetches can use an
//! index that covers only some of the conditions.

use super::scalar_paths::{compared_column, compares_an_expression_of};
use super::{BinaryOp, Expr, IndexKind, IndexMeta};

/// One of the conditions that a filter joins with `AND`.
#[derive(Debug, Clone)]
pub struct Condition<'a, A> {
    pub expr: &'a Expr<A>,
    comparison: Option<Comparison>,
}

#[derive(Debug, Clone)]
struct Comparison {
    column: String,
    equality: bool,
}

impl<A> Condition<'_, A> {
    /// The column that this condition compares with a constant. It is not
    /// `NULL` in any row that satisfies the condition.
    #[must_use]
    pub fn compared_column(&self) -> Option<&str> {
        self.comparison
            .as_ref()
            .map(|comparison| comparison.column.as_str())
    }
}

/// Whether `condition` compares one column with a constant that an index scan
/// can start or end at.
#[must_use]
pub fn is_comparison<A: Clone + std::fmt::Debug>(condition: &Expr<A>) -> bool {
    compared_column(condition).is_some()
}

/// Splits `filter` at its top-level `AND`s.
#[must_use]
pub fn conditions<A: Clone + std::fmt::Debug>(filter: &Expr<A>) -> Vec<Condition<'_, A>> {
    let mut conditions = Vec::new();
    let mut pending = vec![filter];
    while let Some(expr) = pending.pop() {
        if let Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } = expr
        {
            pending.push(right);
            pending.push(left);
        } else {
            let comparison =
                compared_column(expr).map(|(column, equality)| Comparison { column, equality });
            conditions.push(Condition { expr, comparison });
        }
    }
    conditions
}

/// The conditions, of those that all have to hold, that bound a scan of
/// `index`: comparisons of its leading keys with constants.
///
/// `None` when rows that satisfy the conditions can be missing from the index,
/// because it is partial and they do not imply its predicate.
#[must_use]
pub fn conditions_on_index<'a, A: Clone + std::fmt::Debug>(
    conditions: &[Condition<'a, A>],
    index: &IndexMeta,
) -> Option<Vec<&'a Expr<A>>> {
    if index.kind != IndexKind::Scalar || !implies_predicate(conditions, index) {
        return None;
    }
    let mut usable = Vec::new();
    if index.expressions.is_empty() {
        for field in index.normalized_fields() {
            let key = cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(&field);
            let mut equality = false;
            for condition in conditions {
                if let Some(comparison) = condition.comparison.as_ref() {
                    if comparison.column == key {
                        usable.push(condition.expr);
                        equality |= comparison.equality;
                    }
                }
            }
            if !equality {
                break;
            }
        }
    } else {
        let fields = index.normalized_fields();
        usable.extend(
            conditions
                .iter()
                .filter(|condition| match condition.compared_column() {
                    Some(column) => fields.iter().any(|field| {
                        cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(field)
                            == column
                    }),
                    None => compares_an_expression_of(condition.expr, index),
                })
                .map(|condition| condition.expr),
        );
    }
    Some(usable)
}

fn implies_predicate<A: Clone + std::fmt::Debug>(
    given: &[Condition<'_, A>],
    index: &IndexMeta,
) -> bool {
    let Some(predicate) = index.predicate.as_deref() else {
        return true;
    };
    let Ok(predicate) = serde_json::from_str::<Expr<A>>(predicate) else {
        return false;
    };
    let spelled = |expr: &Expr<A>| serde_json::to_string(expr).ok();
    conditions(&predicate).into_iter().all(|required| {
        let required = spelled(required.expr);
        required.is_some()
            && given
                .iter()
                .any(|condition| spelled(condition.expr) == required)
    })
}

#[cfg(test)]
#[path = "index_conditions_tests.rs"]
mod tests;
