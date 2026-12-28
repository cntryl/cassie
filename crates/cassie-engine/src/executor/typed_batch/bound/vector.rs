//! Column-at-a-time evaluation of integer expressions.
//!
//! The lane evaluator walks the tree once per lane and returns a `Cell` from
//! every node. For an aggregate input such as
//! `CASE WHEN kind = 'asset' THEN debit - credit ELSE 0 END` that walk is the
//! cost. Here every node answers a chunk of lanes at once, as typed vectors a
//! tight loop fills.
//!
//! A chunk is evaluated eagerly (a `CASE` computes every branch), so a shape
//! whose branches could raise an error the lane evaluator raises lazily must
//! decline. Only comparisons, boolean logic and integer arithmetic qualify,
//! and arithmetic that would raise a range error declines the chunk: the lane
//! evaluator then raises that error for the lane that owns it.

use super::{Bound, Leaf, TableKind};
use crate::executor::typed_batch::column::{Lanes, Slot};
use crate::executor::typed_batch::{Cell, TypedBatch};
use crate::sql::ast::BinaryOp;
use crate::types::integer;

/// Lanes answered together.
pub(in crate::executor::typed_batch) const CHUNK: usize = 1024;

/// Bytes one node's vectors hold for a chunk.
pub(in crate::executor::typed_batch) const NODE_BYTES: usize =
    CHUNK * (size_of::<i64>() + 2 * size_of::<bool>() + size_of::<usize>());

/// The lanes of one chunk, as positions of the batch's stored columns.
pub(in crate::executor::typed_batch) struct Chunk {
    pub(in crate::executor::typed_batch) positions: Vec<usize>,
}

impl Chunk {
    /// Lanes `start..start + CHUNK` of `batch` (fewer at its end).
    pub(in crate::executor::typed_batch) fn new(batch: &TypedBatch, start: usize) -> Option<Self> {
        let end = batch.len().min(start.saturating_add(CHUNK));
        let positions = (start..end)
            .map(|lane| batch.position(lane).ok())
            .collect::<Option<Vec<_>>>()?;
        Some(Self { positions })
    }

    pub(in crate::executor::typed_batch) fn len(&self) -> usize {
        self.positions.len()
    }
}

/// One node's answers for a chunk.
pub(in crate::executor::typed_batch) enum Vector {
    /// Every lane is NULL, of no type yet.
    Null,
    Int {
        values: Vec<i64>,
        valid: Vec<bool>,
    },
    Bool {
        values: Vec<bool>,
        valid: Vec<bool>,
    },
}

impl Vector {
    /// The integers and validity of an integer or NULL answer.
    pub(in crate::executor::typed_batch) fn integers(
        self,
        len: usize,
    ) -> Option<(Vec<i64>, Vec<bool>)> {
        self.into_int(len)
    }

    fn into_int(self, len: usize) -> Option<(Vec<i64>, Vec<bool>)> {
        match self {
            Self::Null => Some((vec![0; len], vec![false; len])),
            Self::Int { values, valid } => Some((values, valid)),
            Self::Bool { .. } => None,
        }
    }

    pub(in crate::executor::typed_batch) fn into_bool(
        self,
        len: usize,
    ) -> Option<(Vec<bool>, Vec<bool>)> {
        match self {
            Self::Null => Some((vec![false; len], vec![false; len])),
            Self::Bool { values, valid } => Some((values, valid)),
            Self::Int { .. } => None,
        }
    }

    fn is_valid(&self, len: usize) -> Vec<bool> {
        match self {
            Self::Null => vec![false; len],
            Self::Int { valid, .. } | Self::Bool { valid, .. } => valid.clone(),
        }
    }
}

fn splat(cell: Cell<'_>, len: usize) -> Option<Vector> {
    match cell {
        Cell::Null => Some(Vector::Null),
        Cell::Integer(value) => Some(Vector::Int {
            values: vec![value; len],
            valid: vec![true; len],
        }),
        Cell::Boolean(value) => Some(Vector::Bool {
            values: vec![value; len],
            valid: vec![true; len],
        }),
        _ => None,
    }
}

fn lanes_vector(lanes: &Lanes<'_>, chunk: &Chunk) -> Option<Vector> {
    let values = match lanes {
        Lanes::Integer(values) => chunk
            .positions
            .iter()
            .map(|position| values.get(*position).copied())
            .collect::<Option<Vec<_>>>()?,
        Lanes::GatheredInteger { positions, values } => chunk
            .positions
            .iter()
            .map(|position| values.get(*positions.get(*position)?).copied())
            .collect::<Option<Vec<_>>>()?,
        Lanes::Coded { .. } => return None,
    };
    Some(Vector::Int {
        valid: vec![true; values.len()],
        values,
    })
}

fn leaf_vector(leaf: &Leaf<'_>, chunk: &Chunk) -> Option<Vector> {
    match leaf {
        Leaf::Lanes(lanes) => lanes_vector(lanes, chunk),
        Leaf::Constant(cell) => splat(*cell, chunk.len()),
    }
}

fn table_vector(
    lanes: &Lanes<'_>,
    results: &[Cell<'_>],
    nulls: Cell<'_>,
    kind: TableKind,
    chunk: &Chunk,
) -> Option<Vector> {
    let len = chunk.len();
    #[cfg(test)]
    super::super::input_work::record(|work| work.tables += 1);
    let mut integers = Vec::with_capacity(len);
    let mut booleans = Vec::with_capacity(len);
    let mut valid = Vec::with_capacity(len);
    for position in &chunk.positions {
        let cell = match lanes.slot(*position) {
            Slot::Code(code) => *results.get(code)?,
            Slot::Null => nulls,
            Slot::Outside => return None,
        };
        valid.push(!matches!(cell, Cell::Null));
        match kind {
            TableKind::Integer => integers.push(if let Cell::Integer(value) = cell {
                value
            } else {
                0
            }),
            TableKind::Boolean => booleans.push(matches!(cell, Cell::Boolean(true))),
            TableKind::Other => return None,
        }
    }
    Some(match kind {
        TableKind::Integer => Vector::Int {
            values: integers,
            valid,
        },
        _ => Vector::Bool {
            values: booleans,
            valid,
        },
    })
}

fn operator(op: &BinaryOp, left: Vector, right: Vector, len: usize) -> Option<Vector> {
    match op {
        BinaryOp::Integer { operation, width } => {
            #[cfg(test)]
            super::super::input_work::record(|work| {
                work.chunks += 1;
                work.arithmetic += len;
            });
            let ((left, left_valid), (right, right_valid)) =
                (left.into_int(len)?, right.into_int(len)?);
            let mut values = vec![0; len];
            let mut valid = vec![false; len];
            for lane in 0..len {
                if left_valid[lane] && right_valid[lane] {
                    values[lane] =
                        integer::arithmetic(*width, *operation, left[lane], right[lane]).ok()?;
                    valid[lane] = true;
                }
            }
            Some(Vector::Int { values, valid })
        }
        BinaryOp::Eq
        | BinaryOp::NotEq
        | BinaryOp::Lt
        | BinaryOp::Lte
        | BinaryOp::Gt
        | BinaryOp::Gte => {
            let ((left, left_valid), (right, right_valid)) =
                (left.into_int(len)?, right.into_int(len)?);
            let mut values = vec![false; len];
            let mut valid = vec![false; len];
            for lane in 0..len {
                if left_valid[lane] && right_valid[lane] {
                    let order = left[lane].cmp(&right[lane]);
                    values[lane] = match op {
                        BinaryOp::Eq => order.is_eq(),
                        BinaryOp::NotEq => !order.is_eq(),
                        BinaryOp::Lt => order.is_lt(),
                        BinaryOp::Lte => !order.is_gt(),
                        BinaryOp::Gt => order.is_gt(),
                        _ => !order.is_lt(),
                    };
                    valid[lane] = true;
                }
            }
            Some(Vector::Bool { values, valid })
        }
        _ => None,
    }
}

fn chunked_operator(op: &BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Integer { .. }
            | BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
    )
}

fn logical(op: &BinaryOp, left: Vector, right: Vector, len: usize) -> Option<Vector> {
    let and = matches!(op, BinaryOp::And);
    if !and && !matches!(op, BinaryOp::Or) {
        return None;
    }
    let ((left, left_valid), (right, right_valid)) = (left.into_bool(len)?, right.into_bool(len)?);
    let mut values = vec![false; len];
    let mut valid = vec![false; len];
    for lane in 0..len {
        let (l, r) = (
            left_valid[lane].then_some(left[lane]),
            right_valid[lane].then_some(right[lane]),
        );
        let answer = if and {
            match (l, r) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            }
        } else {
            match (l, r) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            }
        };
        if let Some(answer) = answer {
            values[lane] = answer;
            valid[lane] = true;
        }
    }
    Some(Vector::Bool { values, valid })
}

impl Bound<'_> {
    /// Whether every node of this tree has a chunked form, so only a value can
    /// still make a chunk decline.
    pub(in crate::executor::typed_batch) fn is_chunked(&self) -> bool {
        match self {
            Self::Constant(cell) => {
                matches!(cell, Cell::Null | Cell::Integer(_) | Cell::Boolean(_))
            }
            Self::Lanes(lanes) => {
                matches!(**lanes, Lanes::Integer(_) | Lanes::GatheredInteger { .. })
            }
            Self::Pair(pair) => {
                chunked_operator(pair.op)
                    && [&pair.left, &pair.right]
                        .into_iter()
                        .all(|leaf| match leaf {
                            Leaf::Lanes(lanes) => {
                                matches!(lanes, Lanes::Integer(_) | Lanes::GatheredInteger { .. })
                            }
                            Leaf::Constant(cell) => {
                                matches!(cell, Cell::Null | Cell::Integer(_) | Cell::Boolean(_))
                            }
                        })
            }
            Self::Binary { op, left, right } => {
                chunked_operator(op) && left.is_chunked() && right.is_chunked()
            }
            Self::Logical { left, right, .. } => left.is_chunked() && right.is_chunked(),
            Self::Table { kind, .. } => !matches!(kind, TableKind::Other),
            Self::Not(operand) | Self::IsNull { operand, .. } => operand.is_chunked(),
            Self::Case {
                branches,
                otherwise,
            } => {
                branches
                    .iter()
                    .all(|(condition, value)| condition.is_chunked() && value.is_chunked())
                    && otherwise.as_deref().is_none_or(Self::is_chunked)
            }
            Self::Column(_) | Self::InList { .. } | Self::Negate(..) | Self::Interpret { .. } => {
                false
            }
        }
    }

    /// This node's answers for `chunk`, or `None` when its shape or a value in
    /// the chunk needs the lane evaluator.
    pub(in crate::executor::typed_batch) fn vector(&self, chunk: &Chunk) -> Option<Vector> {
        let len = chunk.len();
        match self {
            Self::Constant(cell) => splat(*cell, len),
            Self::Lanes(lanes) => lanes_vector(lanes, chunk),
            Self::Pair(pair) => operator(
                pair.op,
                leaf_vector(&pair.left, chunk)?,
                leaf_vector(&pair.right, chunk)?,
                len,
            ),
            Self::Binary { op, left, right } => {
                operator(op, left.vector(chunk)?, right.vector(chunk)?, len)
            }
            Self::Logical { op, left, right } => {
                logical(op, left.vector(chunk)?, right.vector(chunk)?, len)
            }
            Self::Table {
                lanes,
                results,
                nulls,
                kind,
            } => table_vector(lanes, results, *nulls, *kind, chunk),
            Self::Not(operand) => {
                let (values, valid) = operand.vector(chunk)?.into_bool(len)?;
                Some(Vector::Bool {
                    values: values
                        .iter()
                        .zip(&valid)
                        .map(|(value, valid)| *valid && !value)
                        .collect(),
                    valid,
                })
            }
            Self::IsNull { operand, negated } => {
                let valid = operand.vector(chunk)?.is_valid(len);
                Some(Vector::Bool {
                    values: valid.iter().map(|valid| *valid == *negated).collect(),
                    valid: vec![true; len],
                })
            }
            Self::Case {
                branches,
                otherwise,
            } => {
                #[cfg(test)]
                super::super::input_work::record(|work| work.cases += len);
                let mut values = vec![0; len];
                let mut valid = vec![false; len];
                let mut decided = vec![false; len];
                for (condition, value) in branches {
                    let (truth, truth_valid) = condition.vector(chunk)?.into_bool(len)?;
                    let (value, value_valid) = value.vector(chunk)?.into_int(len)?;
                    for lane in 0..len {
                        if !decided[lane] && truth_valid[lane] && truth[lane] {
                            decided[lane] = true;
                            values[lane] = value[lane];
                            valid[lane] = value_valid[lane];
                        }
                    }
                }
                if let Some(otherwise) = otherwise {
                    let (value, value_valid) = otherwise.vector(chunk)?.into_int(len)?;
                    for lane in 0..len {
                        if !decided[lane] {
                            values[lane] = value[lane];
                            valid[lane] = value_valid[lane];
                        }
                    }
                }
                Some(Vector::Int { values, valid })
            }
            Self::Column(_) | Self::InList { .. } | Self::Negate(..) | Self::Interpret { .. } => {
                None
            }
        }
    }
}
