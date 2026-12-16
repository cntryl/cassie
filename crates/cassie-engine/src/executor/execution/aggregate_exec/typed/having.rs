//! HAVING over finished group rows.
//!
//! A comparison of two `BIGINT` operands (group outputs or integer literals)
//! is decided directly from the row's values; anything else, including a
//! NULL or non-integer operand on a given row, takes the general evaluator.

use crate::executor::batch::BatchRow;
use crate::executor::filter::ControlledFilter;
use crate::executor::QueryError;
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::Value;
use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operand {
    Output(usize),
    Integer(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comparison {
    Eq,
    NotEq,
    Lt,
    Lte,
    Gt,
    Gte,
}

impl Comparison {
    fn of(op: &BinaryOp) -> Option<Self> {
        Some(match op {
            BinaryOp::Eq => Self::Eq,
            BinaryOp::NotEq => Self::NotEq,
            BinaryOp::Lt => Self::Lt,
            BinaryOp::Lte => Self::Lte,
            BinaryOp::Gt => Self::Gt,
            BinaryOp::Gte => Self::Gte,
            _ => return None,
        })
    }

    fn holds(self, order: Ordering) -> bool {
        match self {
            Self::Eq => order.is_eq(),
            Self::NotEq => order.is_ne(),
            Self::Lt => order.is_lt(),
            Self::Lte => order.is_le(),
            Self::Gt => order.is_gt(),
            Self::Gte => order.is_ge(),
        }
    }
}

/// A HAVING predicate over rows whose entries are named `names`, in order.
pub(super) struct Having<'a> {
    filter: ControlledFilter<'a>,
    fast: Option<(Operand, Comparison, Operand)>,
}

impl<'a> Having<'a> {
    pub(super) fn new(filter: ControlledFilter<'a>, expr: &Expr, names: &[&str]) -> Self {
        let operand = |expr: &Expr| match expr {
            Expr::Column(name) => names
                .iter()
                .position(|candidate| candidate == name)
                .map(Operand::Output),
            Expr::IntegerLiteral(value) => Some(Operand::Integer(*value)),
            _ => None,
        };
        let fast = match expr {
            Expr::Binary { left, op, right } => {
                match (operand(left), Comparison::of(op), operand(right)) {
                    (Some(left), Some(comparison), Some(right)) => Some((left, comparison, right)),
                    _ => None,
                }
            }
            _ => None,
        };
        Self { filter, fast }
    }

    /// The predicate's answer from output values alone, where `output(index)`
    /// is the group's output at `index`. `None` when only the general
    /// evaluator, over a finished row, can decide it.
    pub(super) fn decide<'v>(&self, output: impl Fn(usize) -> Option<&'v Value>) -> Option<bool> {
        let (left, comparison, right) = self.fast?;
        let integer = |operand| match operand {
            Operand::Integer(value) => Some(value),
            Operand::Output(index) => match output(index) {
                Some(Value::Int64(value)) => Some(*value),
                _ => None,
            },
        };
        Some(comparison.holds(integer(left)?.cmp(&integer(right)?)))
    }

    /// Whether `row`, group `position` of the output, satisfies the predicate
    /// (SQL true; false and NULL drop it).
    pub(super) fn keeps(&self, row: &BatchRow, position: usize) -> Result<bool, QueryError> {
        let entries = row.entries();
        if let Some(kept) = self.decide(|index| entries.get(index).map(|(_, value)| value)) {
            return Ok(kept);
        }
        self.filter.matches_at(row, position)
    }

    #[cfg(test)]
    pub(super) fn is_fast(&self) -> bool {
        self.fast.is_some()
    }
}
