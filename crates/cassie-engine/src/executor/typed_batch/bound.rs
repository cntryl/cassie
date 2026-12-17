//! A native expression resolved once per batch.
//!
//! The per-lane interpreter in `operations.rs` looks each column reference and
//! each date literal up by node address at every lane. A [`Bound`] tree holds
//! the resolved column position or constant cell in the node itself, so a lane
//! costs a walk of the tree and no searches. A shape the tree does not model,
//! and a reference that cannot resolve, keeps its interpreter node, so the
//! answer, including a lazy error that no lane may ever raise, is the same.

use std::mem::size_of;

use super::operations::{
    is_null, native_binary, native_operator, native_value_with_date_literals,
    prepared_date_literal, truth, Prepared,
};
use super::{Cell, QueryError, TypedBatch};
use crate::executor::retained_memory::mul;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::Value;

pub(super) enum Bound<'a> {
    Column(usize),
    /// A column whose views were resolved once; reads skip them.
    Lanes(Box<super::column::Lanes<'a>>),
    Constant(Cell<'a>),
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
    let bytes = mul(node_count(expr), 2 * size_of::<Bound<'_>>())?;
    Ok(controls.reserve_query_memory(bytes)?)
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
        match expr {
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
            Expr::Binary { left, op, right } => Self::Binary {
                op,
                left: child(left),
                right: child(right),
            },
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
            } => Self::InList {
                probe: child(probe),
                values,
                negated: *negated,
            },
            _ => interpret(),
        }
    }

    pub(super) fn eval(&self, batch: &'a TypedBatch, lane: usize) -> Result<Cell<'a>, QueryError> {
        match self {
            Self::Column(index) => batch.cell(*index, lane),
            Self::Lanes(lanes) => lanes.cell(batch.position(lane)?),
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
                otherwise
                    .as_deref()
                    .map_or(Ok(Cell::Null), |value| value.eval(batch, lane))
            }
            Self::InList {
                probe,
                values,
                negated,
            } => super::native_scalar::in_list(probe.eval(batch, lane)?, values, *negated),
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
}
