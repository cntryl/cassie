//! A native expression resolved once per batch.
//!
//! The per-lane interpreter in `operations.rs` looks each column reference and
//! each date literal up by node address at every lane. A [`Bound`] tree holds
//! the resolved column position or constant cell in the node itself, so a lane
//! costs a walk of the tree and no searches. A shape the tree does not model,
//! and a reference that cannot resolve, keeps its interpreter node, so the
//! answer, including a lazy error that no lane may ever raise, is the same.

use std::mem::size_of;

use super::column::Slot;
use super::operations::{
    is_null, native_binary, native_operator, native_value_with_date_literals,
    prepared_date_literal, truth, Prepared,
};
use super::{Cell, QueryError, TypedBatch};
use crate::executor::retained_memory::{add, mul};
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::Value;

mod vector;
pub(super) use vector::{Chunk, CHUNK, NODE_BYTES};

/// What the results of a [`Bound::Table`] hold, for chunked evaluation.
#[derive(Clone, Copy)]
pub(super) enum TableKind {
    Integer,
    Boolean,
    Other,
}

impl TableKind {
    fn of(results: &[Cell<'_>], nulls: Cell<'_>) -> Self {
        let all = |keep: fn(&Cell<'_>) -> bool| results.iter().chain([&nulls]).all(keep);
        if all(|cell| matches!(cell, Cell::Integer(_) | Cell::Null)) {
            Self::Integer
        } else if all(|cell| matches!(cell, Cell::Boolean(_) | Cell::Null)) {
            Self::Boolean
        } else {
            Self::Other
        }
    }
}

pub(super) enum Bound<'a> {
    Column(usize),
    /// A column whose views were resolved once; reads skip them.
    Lanes(Box<super::column::Lanes<'a>>),
    Constant(Cell<'a>),
    /// An operator over two leaves, read directly without descending.
    Pair(Box<Pair<'a>>),
    /// An expression over one dictionary-coded column and constants, answered
    /// once per distinct entry: a lane looks its entry's result up.
    Table {
        lanes: Box<super::column::Lanes<'a>>,
        results: Vec<Cell<'a>>,
        /// The answer for a NULL lane.
        nulls: Cell<'a>,
        kind: TableKind,
    },
    Binary {
        op: &'a BinaryOp,
        left: Box<Self>,
        right: Box<Self>,
    },
    Logical {
        op: &'a BinaryOp,
        left: Box<Self>,
        right: Box<Self>,
    },
    Case {
        branches: Vec<(Self, Self)>,
        otherwise: Option<Box<Self>>,
    },
    InList {
        probe: Box<Self>,
        values: &'a [Expr],
        negated: bool,
    },
    IsNull {
        operand: Box<Self>,
        negated: bool,
    },
    Not(Box<Self>),
    Interpret {
        expr: &'a Expr,
        params: &'a [Value],
        prepared: &'a Prepared,
    },
}

/// One operand of a fused node.
pub(super) enum Leaf<'a> {
    Lanes(super::column::Lanes<'a>),
    Constant(Cell<'a>),
}

impl<'a> Leaf<'a> {
    #[inline]
    fn read(&self, position: usize) -> Result<Cell<'a>, QueryError> {
        match self {
            Self::Lanes(lanes) => lanes.cell(position),
            Self::Constant(cell) => Ok(*cell),
        }
    }
}

pub(super) struct Pair<'a> {
    op: &'a BinaryOp,
    left: Leaf<'a>,
    right: Leaf<'a>,
}

/// Most dictionary entries a table answers for; a larger dictionary keeps
/// evaluating per lane.
const TABLE_ENTRIES: usize = 512;

/// The result for each entry of a dictionary column, and for a NULL lane,
/// when every one evaluates to a value (so no lane could raise an error the
/// interpreter would raise lazily) that holds no borrow.
fn table<'a>(
    lanes: &super::column::Lanes<'a>,
    limit: usize,
    answer: impl Fn(Cell<'a>) -> Result<Cell<'a>, QueryError>,
) -> Option<(Vec<Cell<'a>>, Cell<'a>)> {
    let count = lanes.entry_count().filter(|count| *count <= limit)?;
    let owned = |cell: Cell<'a>| {
        matches!(
            cell,
            Cell::Null | Cell::Integer(_) | Cell::Float(_) | Cell::Boolean(_)
        )
        .then_some(cell)
    };
    let results = (0..count)
        .map(|code| owned(answer(lanes.entry(code)?).ok()?))
        .collect::<Option<Vec<_>>>()?;
    let nulls = if lanes.has_nulls() {
        owned(answer(Cell::Null).ok()?)?
    } else {
        Cell::Null
    };
    Some((results, nulls))
}

/// Entries a table may cover in `batch`: a table answers once per entry what
/// a lane would otherwise answer, so it must not have more than half as many
/// entries as the batch has lanes.
fn table_limit(batch: &TypedBatch) -> usize {
    TABLE_ENTRIES.min(batch.len() / 2)
}

/// Nodes that may hold a table, for the memory a tree can retain.
fn table_nodes(expr: &Expr) -> usize {
    let own = usize::from(matches!(
        expr,
        Expr::InList { .. }
            | Expr::Binary {
                op: _,
                left: _,
                right: _
            }
    ));
    let mut count = own;
    expr.for_each_child(|child| count = count.saturating_add(table_nodes(child)));
    count
}

fn node_count(expr: &Expr) -> usize {
    let mut count = 1_usize;
    expr.for_each_child(|child| count = count.saturating_add(node_count(child)));
    count
}

/// Admits the heap a tree bound from `expr` holds: one node and one box slot
/// per expression node.
///
/// # Errors
/// Returns the budget error when the tree does not fit.
pub(super) fn admit(
    controls: &QueryExecutionControls,
    expr: &Expr,
) -> Result<QueryMemoryReservation, QueryError> {
    let bytes = add(
        mul(node_count(expr), 2 * size_of::<Bound<'_>>())?,
        mul(table_nodes(expr), TABLE_ENTRIES * size_of::<Cell<'_>>())?,
    )?;
    Ok(controls.reserve_query_memory(bytes)?)
}

/// Memory for the vectors chunked evaluation of `expr` holds.
pub(super) fn admit_vectors(
    controls: &QueryExecutionControls,
    expr: &Expr,
) -> Result<QueryMemoryReservation, QueryError> {
    Ok(controls.reserve_query_memory(mul(node_count(expr), NODE_BYTES)?)?)
}

#[cfg(test)]
pub(super) fn integer_kernel_scratch_bytes(expr: &Expr) -> Result<usize, QueryError> {
    let bound_bytes = add(
        mul(node_count(expr), 2 * size_of::<Bound<'_>>())?,
        mul(table_nodes(expr), TABLE_ENTRIES * size_of::<Cell<'_>>())?,
    )?;
    add(bound_bytes, mul(node_count(expr), NODE_BYTES)?)
}

impl<'a> Bound<'a> {
    pub(super) fn bind(
        expr: &'a Expr,
        batch: &'a TypedBatch,
        params: &'a [Value],
        prepared: &'a Prepared,
    ) -> Self {
        let interpret = || Self::Interpret {
            expr,
            params,
            prepared,
        };
        let child = |expr| Box::new(Self::bind(expr, batch, params, prepared));
        let dictionary_limit = table_limit(batch);
        let bound = match expr {
            Expr::Column(name) => prepared
                .column(expr)
                .or_else(|| batch.column_index(name))
                .map_or_else(interpret, |index| {
                    batch
                        .columns
                        .get()
                        .get(index)
                        .and_then(super::column::Column::lanes)
                        .map_or(Self::Column(index), |lanes| Self::Lanes(Box::new(lanes)))
                }),
            Expr::Param(index) => {
                Self::Constant(params.get(*index).map_or(Cell::Null, Cell::Scalar))
            }
            Expr::IntegerLiteral(value) => Self::Constant(Cell::Integer(*value)),
            Expr::NumberLiteral(value) => Self::Constant(Cell::Float(*value)),
            Expr::BoolLiteral(value) => Self::Constant(Cell::Boolean(*value)),
            Expr::StringLiteral(value) => Self::Constant(
                prepared_date_literal(expr, prepared).unwrap_or(Cell::Text(value.as_str())),
            ),
            Expr::Cast { .. } => {
                prepared_date_literal(expr, prepared).map_or_else(interpret, Self::Constant)
            }
            Expr::Null => Self::Constant(Cell::Null),
            Expr::IsNull {
                expr: operand,
                negated,
            } => Self::IsNull {
                operand: child(operand),
                negated: *negated,
            },
            Expr::Not { expr: operand } => Self::Not(child(operand)),
            Expr::Binary {
                left,
                op: op @ (BinaryOp::And | BinaryOp::Or),
                right,
            } => Self::Logical {
                op,
                left: child(left),
                right: child(right),
            },
            Expr::Binary { left, op, right } => {
                Self::fuse(op, dictionary_limit, *child(left), *child(right))
            }
            Expr::Case {
                operand: None,
                branches,
                else_expr,
            } => Self::Case {
                branches: branches
                    .iter()
                    .map(|(condition, value)| {
                        (
                            Self::bind(condition, batch, params, prepared),
                            Self::bind(value, batch, params, prepared),
                        )
                    })
                    .collect(),
                otherwise: else_expr.as_deref().map(child),
            },
            Expr::InList {
                expr: probe,
                values,
                negated,
            } => match *child(probe) {
                Self::Lanes(lanes) => {
                    match table(&lanes, dictionary_limit, |entry| {
                        super::native_scalar::in_list(entry, values, *negated)
                    }) {
                        Some((results, nulls)) => Self::table_node(lanes, results, nulls),
                        None => Self::InList {
                            probe: Box::new(Self::Lanes(lanes)),
                            values,
                            negated: *negated,
                        },
                    }
                }
                probe => Self::InList {
                    probe: Box::new(probe),
                    values,
                    negated: *negated,
                },
            },
            _ => interpret(),
        }
    }

    #[cfg(test)]
    pub(super) fn contains_dictionary_table(&self) -> bool {
        match self {
            Self::Table { .. } => true,
            Self::Binary { left, right, .. } | Self::Logical { left, right, .. } => {
                left.contains_dictionary_table() || right.contains_dictionary_table()
            }
            Self::Case {
                branches,
                otherwise,
            } => {
                branches.iter().any(|(condition, value)| {
                    condition.contains_dictionary_table() || value.contains_dictionary_table()
                }) || otherwise
                    .as_deref()
                    .is_some_and(|value| value.contains_dictionary_table())
            }
            Self::InList { probe, .. }
            | Self::IsNull { operand: probe, .. }
            | Self::Not(probe) => probe.contains_dictionary_table(),
            Self::Column(_)
            | Self::Lanes(_)
            | Self::Constant(_)
            | Self::Pair(_)
            | Self::Interpret { .. } => false,
        }
    }

    pub(super) fn eval(&self, batch: &'a TypedBatch, lane: usize) -> Result<Cell<'a>, QueryError> {
        match self {
            Self::Column(index) => batch.cell(*index, lane),
            Self::Lanes(lanes) => lanes.cell(batch.position(lane)?),
            Self::Pair(pair) => {
                let position = batch.position(lane)?;
                native_operator(
                    pair.op,
                    pair.left.read(position)?,
                    pair.right.read(position)?,
                )
            }
            Self::Table {
                lanes,
                results,
                nulls,
                ..
            } => match lanes.slot(batch.position(lane)?) {
                Slot::Code(code) => results.get(code).copied(),
                Slot::Null => Some(*nulls),
                Slot::Outside => None,
            }
            .ok_or_else(|| QueryError::General("dictionary table is missing an entry".to_owned())),
            Self::Constant(cell) => Ok(*cell),
            Self::Binary { op, left, right } => {
                let left = left.eval(batch, lane)?;
                let right = right.eval(batch, lane)?;
                native_operator(op, left, right)
            }
            Self::Logical { op, left, right } => {
                let left = left.eval(batch, lane)?;
                // As the scalar evaluator does, a deciding left operand skips the right one.
                if truth(left)? == Some(matches!(op, BinaryOp::Or)) {
                    return Ok(left);
                }
                let right = right.eval(batch, lane)?;
                native_binary(op, left, right)
            }
            Self::Case {
                branches,
                otherwise,
            } => {
                for (condition, value) in branches {
                    if truth(condition.eval(batch, lane)?)? == Some(true) {
                        return value.eval(batch, lane);
                    }
                }
                otherwise.as_deref().map_or(Ok(Cell::Null), |value| {
                    value.eval(batch, lane)
                })
            }
            Self::InList {
                probe,
                values,
                negated,
            } => super::native_scalar::in_list(
                probe.eval(batch, lane)?,
                values,
                *negated,
            ),
            Self::IsNull { operand, negated } => Ok(Cell::Boolean(
                is_null(operand.eval(batch, lane)?) != *negated,
            )),
            Self::Not(operand) => Ok(truth(operand.eval(batch, lane)?)?
                .map_or(Cell::Null, |value| Cell::Boolean(!value))),
            Self::Interpret {
                expr,
                params,
                prepared,
            } => native_value_with_date_literals(batch, lane, expr, params, prepared),
        }
    }

    fn table_node(
        lanes: Box<super::column::Lanes<'a>>,
        results: Vec<Cell<'a>>,
        nulls: Cell<'a>,
    ) -> Self {
        let kind = TableKind::of(&results, nulls);
        Self::Table {
            lanes,
            results,
            nulls,
            kind,
        }
    }

    fn into_leaf(self) -> Result<Leaf<'a>, Self> {
        match self {
            Self::Lanes(lanes) => Ok(Leaf::Lanes(*lanes)),
            Self::Constant(cell) => Ok(Leaf::Constant(cell)),
            other => Err(other),
        }
    }

    fn from_leaf(leaf: Leaf<'a>) -> Self {
        match leaf {
            Leaf::Lanes(lanes) => Self::Lanes(Box::new(lanes)),
            Leaf::Constant(cell) => Self::Constant(cell),
        }
    }

    /// `left op right`, as one node when both sides are leaves.
    fn fuse(op: &'a BinaryOp, limit: usize, left: Self, right: Self) -> Self {
        let (left, right) = match (left.into_leaf(), right.into_leaf()) {
            (Ok(left), Ok(right)) => (left, right),
            (Ok(left), Err(right)) => {
                return Self::Binary {
                    op,
                    left: Box::new(Self::from_leaf(left)),
                    right: Box::new(right),
                }
            }
            (Err(left), Ok(right)) => {
                return Self::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(Self::from_leaf(right)),
                }
            }
            (Err(left), Err(right)) => {
                return Self::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                }
            }
        };
        match (left, right) {
            (Leaf::Lanes(lanes), Leaf::Constant(constant)) => {
                match table(&lanes, limit, |entry| native_operator(op, entry, constant)) {
                    Some((results, nulls)) => Self::table_node(Box::new(lanes), results, nulls),
                    None => Self::pair(op, Leaf::Lanes(lanes), Leaf::Constant(constant)),
                }
            }
            (Leaf::Constant(constant), Leaf::Lanes(lanes)) => {
                match table(&lanes, limit, |entry| native_operator(op, constant, entry)) {
                    Some((results, nulls)) => Self::table_node(Box::new(lanes), results, nulls),
                    None => Self::pair(op, Leaf::Constant(constant), Leaf::Lanes(lanes)),
                }
            }
            (left, right) => Self::pair(op, left, right),
        }
    }

    fn pair(op: &'a BinaryOp, left: Leaf<'a>, right: Leaf<'a>) -> Self {
        Self::Pair(Box::new(Pair { op, left, right }))
    }

}

/// Whether a side-effect-free native form can be represented by a structural cache key.
pub(super) fn memo_eligible(expr: &Expr) -> bool {
    match expr {
        Expr::Column(_)
        | Expr::Param(_)
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Null => true,
        Expr::Binary { left, right, .. } => memo_eligible(left) && memo_eligible(right),
        Expr::Case {
            operand: None,
            branches,
            else_expr,
        } => {
            branches
                .iter()
                .all(|(condition, value)| memo_eligible(condition) && memo_eligible(value))
                && else_expr.as_deref().is_none_or(memo_eligible)
        }
        Expr::IsNull { expr, .. } | Expr::Not { expr } => memo_eligible(expr),
        _ => false,
    }
}

/// Whether this node does work whose result can be shared across aggregate specs.
pub(super) fn memo_candidate(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Binary { .. } | Expr::Case { .. } | Expr::IsNull { .. } | Expr::Not { .. }
    ) && memo_eligible(expr)
}

struct DebugLength(usize);

impl std::fmt::Write for DebugLength {
    fn write_str(&mut self, value: &str) -> std::fmt::Result {
        self.0 = self.0.checked_add(value.len()).ok_or(std::fmt::Error)?;
        Ok(())
    }
}

/// Exact key length without allocating, for pre-admitting the reuse plan.
pub(super) fn memo_key_len(expr: &Expr) -> Option<usize> {
    if !memo_candidate(expr) {
        return None;
    }
    let mut length = DebugLength(0);
    std::fmt::write(&mut length, format_args!("{expr:?}")).ok()?;
    Some(length.0)
}

/// A structural key for the side-effect-free forms eligible for reuse.
pub(super) fn memo_key(expr: &Expr) -> Option<String> {
    let length = memo_key_len(expr)?;
    let mut key = String::new();
    key.try_reserve_exact(length).ok()?;
    std::fmt::write(&mut key, format_args!("{expr:?}")).ok()?;
    Some(key)
}
