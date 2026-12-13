//! Vectorized selection for conjunctions of integer range predicates.
//!
//! A predicate qualifies when every `AND`ed leaf compares one SQL integer
//! column with an integer literal or parameter (`=`, `<>`, `<`, `<=`, `>`,
//! `>=`, with the literal on either side) or is a `BETWEEN` over such
//! operands. Each leaf becomes an inclusive range, possibly negated. A lane
//! is selected only when every leaf is TRUE, so a NULL lane never matches,
//! exactly as the scalar interpreter's three-valued result is filtered.
//! Anything else returns `None` and keeps the interpreter.

use super::validity::Validity;
use super::TypedBatch;
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::{DataType, Value};

/// One leaf: lanes whose value lies in `low..=high`, or outside it when
/// `negated`. An empty range (`low > high`) selects nothing unless negated.
pub(super) struct IntegerRange<'a> {
    values: &'a [i64],
    validity: &'a Validity,
    low: i64,
    high: i64,
    negated: bool,
}

impl IntegerRange<'_> {
    fn matches(&self, position: usize) -> bool {
        if !self.validity.is_valid(position) {
            return false;
        }
        let value = self.values[position];
        let inside = self.low <= value && value <= self.high;
        inside != self.negated
    }
}

/// The ranges of `expression` over `batch`, or `None` when any leaf falls
/// outside the supported forms.
pub(super) fn compile<'a>(
    batch: &'a TypedBatch,
    expression: &Expr,
    params: &[Value],
) -> Option<Vec<IntegerRange<'a>>> {
    let mut ranges = Vec::new();
    collect(batch, expression, params, &mut ranges).then_some(ranges)
}

/// Whether every range selects the lane at `position`.
pub(super) fn selects(ranges: &[IntegerRange<'_>], position: usize) -> bool {
    ranges.iter().all(|range| range.matches(position))
}

fn collect<'a>(
    batch: &'a TypedBatch,
    expression: &Expr,
    params: &[Value],
    ranges: &mut Vec<IntegerRange<'a>>,
) -> bool {
    match expression {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => collect(batch, left, params, ranges) && collect(batch, right, params, ranges),
        Expr::Binary { left, op, right } => {
            let (column, literal, op) =
                match (integer_column(batch, left), integer_operand(right, params)) {
                    (Some(column), Some(literal)) => (column, literal, op.clone()),
                    _ => match (integer_operand(left, params), integer_column(batch, right)) {
                        (Some(literal), Some(column)) => match mirrored(op) {
                            Some(op) => (column, literal, op),
                            None => return false,
                        },
                        _ => return false,
                    },
                };
            let Some((low, high, negated)) = comparison_range(&op, literal) else {
                return false;
            };
            ranges.push(IntegerRange {
                values: column.0,
                validity: column.1,
                low,
                high,
                negated,
            });
            true
        }
        Expr::Between {
            expr,
            low,
            high,
            negated,
            symmetric,
        } => {
            let (Some(column), Some(mut low), Some(mut high)) = (
                integer_column(batch, expr),
                integer_operand(low, params),
                integer_operand(high, params),
            ) else {
                return false;
            };
            if *symmetric && low > high {
                std::mem::swap(&mut low, &mut high);
            }
            ranges.push(IntegerRange {
                values: column.0,
                validity: column.1,
                low,
                high,
                negated: *negated,
            });
            true
        }
        _ => false,
    }
}

/// `literal op column` as `column op' literal`.
fn mirrored(op: &BinaryOp) -> Option<BinaryOp> {
    Some(match op {
        BinaryOp::Eq => BinaryOp::Eq,
        BinaryOp::NotEq => BinaryOp::NotEq,
        BinaryOp::Lt => BinaryOp::Gt,
        BinaryOp::Lte => BinaryOp::Gte,
        BinaryOp::Gt => BinaryOp::Lt,
        BinaryOp::Gte => BinaryOp::Lte,
        _ => return None,
    })
}

/// `column op literal` as an inclusive range and negation.
fn comparison_range(op: &BinaryOp, literal: i64) -> Option<(i64, i64, bool)> {
    Some(match op {
        BinaryOp::Eq => (literal, literal, false),
        BinaryOp::NotEq => (literal, literal, true),
        BinaryOp::Lte => (i64::MIN, literal, false),
        BinaryOp::Gte => (literal, i64::MAX, false),
        // An exclusive bound past the integer range leaves an empty range.
        BinaryOp::Lt => literal
            .checked_sub(1)
            .map_or((1, 0, false), |high| (i64::MIN, high, false)),
        BinaryOp::Gt => literal
            .checked_add(1)
            .map_or((1, 0, false), |low| (low, i64::MAX, false)),
        _ => return None,
    })
}

/// The lanes of the one SQL integer column named exactly `expression`.
/// A missing, duplicated or non-integer name keeps the interpreter.
fn integer_column<'a>(
    batch: &'a TypedBatch,
    expression: &Expr,
) -> Option<(&'a [i64], &'a Validity)> {
    let Expr::Column(name) = expression else {
        return None;
    };
    let mut matches = batch
        .schema()
        .iter()
        .enumerate()
        .filter(|(_, (field, _))| field == name);
    let (index, (_, data_type)) = matches.next()?;
    if matches.next().is_some()
        || !matches!(
            data_type,
            DataType::SmallInt | DataType::Int | DataType::BigInt
        )
    {
        return None;
    }
    batch.columns.get().get(index)?.integer_lanes()
}

fn integer_operand(expression: &Expr, params: &[Value]) -> Option<i64> {
    match expression {
        Expr::IntegerLiteral(value) => Some(*value),
        Expr::Param(index) => match params.get(*index)? {
            Value::Int64(value) => Some(*value),
            _ => None,
        },
        _ => None,
    }
}
