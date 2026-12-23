//! Runtime-only outcomes attached to the syntax AST by the engine.

use std::cmp::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;
use cassie_runtime::controls::QueryMemoryReservation;

/// The rows an executed subquery produced, or its deferred execution error.
#[derive(Debug, Clone)]
pub enum SubqueryOutcome {
    Rows(Arc<SubqueryRows>),
    Failed(Arc<Mutex<Option<cassie_runtime::CassieError>>>),
}

/// Wraps a failure so it is raised only if the expression is evaluated.
impl SubqueryOutcome {
    #[must_use]
    pub fn failed(error: cassie_runtime::CassieError) -> Self {
        Self::Failed(Arc::new(Mutex::new(Some(error))))
    }
}

/// Query rows retained under the query's admitted memory reservation.
#[derive(Debug)]
pub struct SubqueryRows {
    pub rows: Vec<Vec<Value>>,
    pub memory: Option<QueryMemoryReservation>,
    sorted: OnceLock<Option<Sorted>>,
}

/// Fewer rows than this are compared one by one.
const LEAST_SORTED_ROWS: usize = 16;

/// The positions of single values of one kind, in the order of the values.
#[derive(Debug)]
struct Sorted {
    positions: Vec<u32>,
    has_null: bool,
}

impl SubqueryRows {
    /// What the search for a value among the rows needs for each of them.
    pub const SEARCH_BYTES_PER_ROW: usize = std::mem::size_of::<u32>();

    #[must_use]
    pub fn new(rows: Vec<Vec<Value>>, memory: Option<QueryMemoryReservation>) -> Self {
        Self {
            rows,
            memory,
            sorted: OnceLock::new(),
        }
    }

    /// Whether `value` equals one of the rows, or `None` when the rows have to
    /// be compared one by one.
    #[must_use]
    pub fn contains(&self, value: &Value) -> Option<Contained> {
        if self.rows.len() < LEAST_SORTED_ROWS {
            return None;
        }
        let sorted = self
            .sorted
            .get_or_init(|| Sorted::of(&self.rows))
            .as_ref()?;
        if value.is_null() {
            return Some(Contained::Unknown);
        }
        if let Some(first) = sorted.positions.first() {
            same_kind_order(value, self.single(*first))?;
        }
        let found = sorted
            .positions
            .binary_search_by(|position| {
                same_kind_order(self.single(*position), value).unwrap_or(Ordering::Less)
            })
            .is_ok();
        Some(match (found, sorted.has_null) {
            (true, _) => Contained::Yes,
            (false, true) => Contained::Unknown,
            (false, false) => Contained::No,
        })
    }

    fn single(&self, position: u32) -> &Value {
        &self.rows[position as usize][0]
    }
}

/// Whether a value is among the rows of a subquery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contained {
    Yes,
    No,
    /// A comparison with `NULL` leaves it open.
    Unknown,
}

impl Sorted {
    fn of(rows: &[Vec<Value>]) -> Option<Self> {
        let mut positions = Vec::with_capacity(rows.len());
        for (position, row) in rows.iter().enumerate() {
            let [value] = row.as_slice() else {
                return None;
            };
            if value.is_null() {
                continue;
            }
            let first = positions
                .first()
                .map_or(value, |first: &u32| &rows[*first as usize][0]);
            same_kind_order(value, first)?;
            positions.push(u32::try_from(position).ok()?);
        }
        let has_null = positions.len() < rows.len();
        positions.sort_unstable_by(|left, right| {
            same_kind_order(&rows[*left as usize][0], &rows[*right as usize][0])
                .unwrap_or(Ordering::Equal)
        });
        Some(Self {
            positions,
            has_null,
        })
    }
}

/// The order of two values of one kind whose equality is that of their parts.
fn same_kind_order(left: &Value, right: &Value) -> Option<Ordering> {
    match (left, right) {
        (Value::String(left), Value::String(right)) => Some(left.cmp(right)),
        (Value::Typed(TypedValue::Date(left)), Value::Typed(TypedValue::Date(right))) => {
            Some(left.cmp(right))
        }
        (Value::Int64(left), Value::Int64(right))
        | (Value::Typed(TypedValue::Timestamp(left)), Value::Typed(TypedValue::Timestamp(right)))
        | (
            Value::Typed(TypedValue::TimestampTz(left)),
            Value::Typed(TypedValue::TimestampTz(right)),
        ) => Some(left.cmp(right)),
        _ => None,
    }
}

impl SubqueryExprWidthError for cassie_sql::ast::SubqueryExpr<SubqueryOutcome> {
    fn width_error(&self, actual: usize) -> cassie_runtime::CassieError {
        let message = match &self.kind {
            cassie_sql::ast::SubqueryKind::Scalar | cassie_sql::ast::SubqueryKind::Array => {
                "subquery must return only one column"
            }
            cassie_sql::ast::SubqueryKind::Row { left, .. }
            | cassie_sql::ast::SubqueryKind::Quantified { left, .. } => {
                if actual > left.len() {
                    "subquery has too many columns"
                } else {
                    "subquery has too few columns"
                }
            }
        };
        cassie_runtime::CassieError::Diagnostic(Box::new(cassie_runtime::DiagnosticError::new(
            "42601", message,
        )))
    }
}

pub trait SubqueryExprWidthError {
    fn width_error(&self, actual: usize) -> cassie_runtime::CassieError;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(values: impl IntoIterator<Item = Value>) -> SubqueryRows {
        SubqueryRows::new(values.into_iter().map(|value| vec![value]).collect(), None)
    }

    #[test]
    fn should_find_values_among_unsorted_rows() {
        // Arrange
        let rows = rows((0..40).map(|value| Value::Int64((value * 7) % 40 * 2)));

        // Act
        let found = [0, 78, 41, -1].map(|value| rows.contains(&Value::Int64(value)));

        // Assert
        assert_eq!(
            found,
            [
                Some(Contained::Yes),
                Some(Contained::Yes),
                Some(Contained::No),
                Some(Contained::No)
            ]
        );
    }

    #[test]
    fn should_answer_unknown_when_a_row_is_null() {
        // Arrange
        let texts = (0..20).map(|value| Value::String(format!("t{value}")));
        let rows = rows(texts.chain([Value::Null]));

        // Act
        let found = ["t7", "t77"].map(|value| rows.contains(&Value::String(value.into())));

        // Assert
        assert_eq!(found, [Some(Contained::Yes), Some(Contained::Unknown)]);
    }

    #[test]
    fn should_leave_mixed_kinds_to_the_comparison() {
        // Arrange
        let integers = rows((0..20).map(Value::Int64));
        let mixed = rows((0..20).map(Value::Int64).chain([Value::Float64(0.5)]));

        // Act
        let found = [
            integers.contains(&Value::Float64(3.0)),
            mixed.contains(&Value::Int64(3)),
        ];

        // Assert
        assert_eq!(found, [None, None]);
    }
}
