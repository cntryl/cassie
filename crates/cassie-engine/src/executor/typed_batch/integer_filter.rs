//! Vectorized selection for `AND`/`OR` trees of integer range predicates.
//!
//! A predicate qualifies when every leaf compares one SQL integer column
//! with an integer literal or parameter (`=`, `<>`, `<`, `<=`, `>`, `>=`,
//! with the literal on either side) or is a `BETWEEN` over such operands,
//! and leaves combine only through `AND` and `OR`. Each leaf becomes an
//! inclusive range, possibly negated, that is TRUE only for a non-NULL lane.
//! A filter keeps exactly the TRUE lanes, and under three-valued logic
//! `AND` is TRUE iff both sides are TRUE and `OR` iff either side is, so
//! plain boolean evaluation of "is TRUE" matches the scalar interpreter.
//! `NOT` would map UNKNOWN to UNKNOWN, not to TRUE, so it is declined, as
//! is anything else; the interpreter then keeps the filter.

use super::{check_lane_controls, QueryError, TypedBatch};
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::{DataType, Value};
use cassie_executor::validity::Validity;
use cassie_runtime::controls::QueryExecutionControls;

/// One leaf: lanes whose value lies in `low..=high`, or outside it when
/// `negated`. An empty range (`low > high`) selects nothing unless negated.
pub(super) struct IntegerRange<'a> {
    values: &'a [i64],
    validity: &'a Validity,
    /// No lane is NULL, so the validity test is skipped.
    all_valid: bool,
    low: i64,
    high: i64,
    negated: bool,
}

impl<'a> IntegerRange<'a> {
    fn new(column: (&'a [i64], &'a Validity), low: i64, high: i64, negated: bool) -> Self {
        Self {
            values: column.0,
            validity: column.1,
            all_valid: matches!(column.1, Validity::AllValid),
            low,
            high,
            negated,
        }
    }

    #[inline]
    fn matches(&self, position: usize) -> bool {
        if !self.all_valid && !self.validity.is_valid(position) {
            return false;
        }
        let value = self.values[position];
        let inside = self.low <= value && value <= self.high;
        inside != self.negated
    }
}

/// A compiled predicate: whether it is TRUE for a lane.
pub(super) enum IntegerPredicate<'a> {
    /// Every range is TRUE (a flattened conjunction of leaves).
    All(Vec<IntegerRange<'a>>),
    /// Every branch is TRUE.
    Both(Box<IntegerPredicate<'a>>, Box<IntegerPredicate<'a>>),
    /// Either branch is TRUE.
    Either(Box<IntegerPredicate<'a>>, Box<IntegerPredicate<'a>>),
}

impl IntegerPredicate<'_> {
    #[inline]
    fn is_true(&self, position: usize) -> bool {
        match self {
            Self::All(ranges) => ranges.iter().all(|range| range.matches(position)),
            Self::Both(left, right) => left.is_true(position) && right.is_true(position),
            Self::Either(left, right) => left.is_true(position) || right.is_true(position),
        }
    }
}

/// The predicate tree of `expression` over `batch`, or `None` when any part
/// falls outside the supported forms.
pub(super) fn compile<'a>(
    batch: &'a TypedBatch,
    expression: &Expr,
    params: &[Value],
) -> Option<IntegerPredicate<'a>> {
    match expression {
        Expr::Binary {
            left,
            op: BinaryOp::Or,
            right,
        } => Some(IntegerPredicate::Either(
            Box::new(compile(batch, left, params)?),
            Box::new(compile(batch, right, params)?),
        )),
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } if contains_or(left) || contains_or(right) => Some(IntegerPredicate::Both(
            Box::new(compile(batch, left, params)?),
            Box::new(compile(batch, right, params)?),
        )),
        _ => {
            let mut ranges = Vec::new();
            collect(batch, expression, params, &mut ranges).then_some(IntegerPredicate::All(ranges))
        }
    }
}

/// Appends to `positions` the base position of every logical lane, of `len`,
/// for which the predicate is TRUE, in lane order; `selection` maps lanes to
/// positions when the batch is narrowed. Each lane checks interruption as an
/// operator loop must.
pub(super) fn select(
    predicate: &IntegerPredicate<'_>,
    selection: Option<&[usize]>,
    len: usize,
    controls: &QueryExecutionControls,
    positions: &mut Vec<usize>,
) -> Result<(), QueryError> {
    if selection.is_none() {
        if let Some((first, second)) = single_ranges(predicate) {
            for position in 0..len {
                check_lane_controls(controls, position)?;
                if first.matches(position) || second.is_some_and(|range| range.matches(position)) {
                    positions.push(position);
                }
            }
            return Ok(());
        }
    }
    match selection {
        None => {
            for position in 0..len {
                check_lane_controls(controls, position)?;
                if predicate.is_true(position) {
                    positions.push(position);
                }
            }
        }
        Some(selected) => {
            for (lane, &position) in selected.iter().enumerate() {
                check_lane_controls(controls, lane)?;
                if predicate.is_true(position) {
                    positions.push(position);
                }
            }
        }
    }
    Ok(())
}

/// A predicate that is one range, or an `OR` of two single ranges, as the
/// ranges to test in order.
fn single_ranges<'p, 'a>(
    predicate: &'p IntegerPredicate<'a>,
) -> Option<(&'p IntegerRange<'a>, Option<&'p IntegerRange<'a>>)> {
    match predicate {
        IntegerPredicate::All(ranges) => match ranges.as_slice() {
            [only] => Some((only, None)),
            _ => None,
        },
        IntegerPredicate::Either(left, right) => {
            let (first, None) = single_ranges(left)? else {
                return None;
            };
            let (second, None) = single_ranges(right)? else {
                return None;
            };
            Some((first, Some(second)))
        }
        IntegerPredicate::Both(..) => None,
    }
}

fn contains_or(expression: &Expr) -> bool {
    match expression {
        Expr::Binary {
            op: BinaryOp::Or, ..
        } => true,
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => contains_or(left) || contains_or(right),
        _ => false,
    }
}

/// Collects a conjunction of leaves; `OR` inside it is not a leaf.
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
            ranges.push(IntegerRange::new(column, low, high, negated));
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
            ranges.push(IntegerRange::new(column, low, high, *negated));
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
