//! Native expressions evaluated a node at a time over a set of lanes.
//!
//! Each node applies the row evaluator's own operators to every lane that
//! reaches it. A CASE branch and the right operand of AND or OR see only the
//! lanes whose earlier operands leave them undecided, exactly as a lane at a
//! time, so a lane evaluates the same nodes either way.

use std::mem::size_of;

use super::{
    invalid, is_null, native_binary, native_operator, prepared_date_literal, truth, Cell, Prepared,
    QueryError, TypedBatch,
};
use crate::executor::retained_memory::mul;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::Value;

/// Every lane's value of `expr`, in lane order.
pub(super) fn evaluate<'a>(
    controls: &QueryExecutionControls,
    batch: &'a TypedBatch,
    expr: &'a Expr,
    params: &'a [Value],
    prepared: &'a Prepared,
) -> Result<Cells<'a>, QueryError> {
    let lanes = (0..batch.len()).collect::<Vec<_>>();
    // Each node holds at most one buffer per lane alongside its operands'.
    let bytes = mul(
        mul(batch.len(), size_of::<Cell<'_>>() + size_of::<usize>())?,
        node_count(expr).saturating_mul(2).saturating_add(1),
    )?;
    let memory = controls.reserve_query_memory(bytes)?;
    let evaluator = Evaluator {
        batch,
        params,
        prepared,
    };
    Ok(Cells {
        cells: evaluator.node(expr, &lanes)?,
        _memory: memory,
    })
}

/// Evaluated cells and the query memory that bounds their buffers.
pub(super) struct Cells<'a> {
    cells: Vec<Cell<'a>>,
    _memory: QueryMemoryReservation,
}

impl<'a> Cells<'a> {
    pub(super) fn iter(&self) -> std::slice::Iter<'_, Cell<'a>> {
        self.cells.iter()
    }
}

fn node_count(expr: &Expr) -> usize {
    match expr {
        Expr::TruthTest { expr, .. } | Expr::IsNull { expr, .. } | Expr::Not { expr } => {
            1 + node_count(expr)
        }
        Expr::Binary { left, right, .. } => 1 + node_count(left) + node_count(right),
        Expr::Case {
            branches,
            else_expr,
            ..
        } => {
            1 + branches
                .iter()
                .map(|(condition, value)| node_count(condition) + node_count(value))
                .sum::<usize>()
                + else_expr.as_deref().map_or(0, node_count)
        }
        Expr::InList { expr, .. } => 1 + node_count(expr),
        _ => 1,
    }
}

struct Evaluator<'a> {
    batch: &'a TypedBatch,
    params: &'a [Value],
    prepared: &'a Prepared,
}

impl<'a> Evaluator<'a> {
    fn node(&self, expr: &'a Expr, lanes: &[usize]) -> Result<Vec<Cell<'a>>, QueryError> {
        if lanes.is_empty() {
            return Ok(Vec::new());
        }
        match expr {
            Expr::Column(name) => {
                let index = match self.prepared.column(expr) {
                    Some(index) => index,
                    None => self
                        .batch
                        .column_index(name)
                        .ok_or_else(|| invalid("native column is absent"))?,
                };
                lanes
                    .iter()
                    .map(|lane| self.batch.cell(index, *lane))
                    .collect()
            }
            Expr::Param(index) => Ok(constant(
                self.params.get(*index).map_or(Cell::Null, Cell::Scalar),
                lanes,
            )),
            Expr::IntegerLiteral(value) => Ok(constant(Cell::Integer(*value), lanes)),
            Expr::NumberLiteral(value) => Ok(constant(Cell::Float(*value), lanes)),
            Expr::BoolLiteral(value) => Ok(constant(Cell::Boolean(*value), lanes)),
            Expr::StringLiteral(value) => Ok(constant(
                prepared_date_literal(expr, self.prepared).unwrap_or(Cell::Text(value)),
                lanes,
            )),
            Expr::Cast { .. } => Ok(constant(
                prepared_date_literal(expr, self.prepared)
                    .ok_or_else(|| invalid("native DATE literal was not prepared"))?,
                lanes,
            )),
            Expr::Null => Ok(constant(Cell::Null, lanes)),
            Expr::TruthTest {
                expr,
                truth: target,
                negated,
            } => self
                .node(expr, lanes)?
                .into_iter()
                .map(|cell| Ok(Cell::Boolean(target.evaluate(truth(cell)?, *negated))))
                .collect(),
            Expr::IsNull { expr, negated } => Ok(self
                .node(expr, lanes)?
                .into_iter()
                .map(|cell| Cell::Boolean(is_null(cell) != *negated))
                .collect()),
            Expr::Not { expr } => self
                .node(expr, lanes)?
                .into_iter()
                .map(|cell| Ok(truth(cell)?.map_or(Cell::Null, |value| Cell::Boolean(!value))))
                .collect(),
            Expr::Binary {
                left,
                op: op @ (BinaryOp::And | BinaryOp::Or),
                right,
            } => self.logical(lanes, left, op, right),
            Expr::Binary { left, op, right } => {
                let left = self.node(left, lanes)?;
                let right = self.node(right, lanes)?;
                left.into_iter()
                    .zip(right)
                    .map(|(left, right)| native_operator(op, left, right))
                    .collect()
            }
            Expr::Case {
                operand: None,
                branches,
                else_expr,
            } => self.case(lanes, branches, else_expr.as_deref()),
            Expr::InList {
                expr,
                values,
                negated,
            } => self
                .node(expr, lanes)?
                .into_iter()
                .map(|probe| super::super::native_scalar::in_list(probe, values, *negated))
                .collect(),
            _ => Err(invalid("unqualified native expression kernel")),
        }
    }

    /// A deciding left operand skips the right one, lane by lane.
    fn logical(
        &self,
        lanes: &[usize],
        left: &'a Expr,
        op: &BinaryOp,
        right: &'a Expr,
    ) -> Result<Vec<Cell<'a>>, QueryError> {
        let mut cells = self.node(left, lanes)?;
        let decides = Some(matches!(op, BinaryOp::Or));
        let mut open = Vec::new();
        for (position, cell) in cells.iter().enumerate() {
            if truth(*cell)? != decides {
                open.push(position);
            }
        }
        let open_lanes = open
            .iter()
            .map(|position| lanes[*position])
            .collect::<Vec<_>>();
        for (position, right) in open.into_iter().zip(self.node(right, &open_lanes)?) {
            cells[position] = native_binary(op, cells[position], right)?;
        }
        Ok(cells)
    }

    /// Each lane takes the first branch whose condition is TRUE for it.
    fn case(
        &self,
        lanes: &[usize],
        branches: &'a [(Expr, Expr)],
        else_expr: Option<&'a Expr>,
    ) -> Result<Vec<Cell<'a>>, QueryError> {
        let mut cells = vec![Cell::Null; lanes.len()];
        let mut open = (0..lanes.len()).collect::<Vec<_>>();
        for (condition, value) in branches {
            if open.is_empty() {
                break;
            }
            let open_lanes = open
                .iter()
                .map(|position| lanes[*position])
                .collect::<Vec<_>>();
            let mut taken = Vec::new();
            let mut rest = Vec::new();
            for (position, condition) in open.iter().zip(self.node(condition, &open_lanes)?) {
                if truth(condition)? == Some(true) {
                    taken.push(*position);
                } else {
                    rest.push(*position);
                }
            }
            self.fill(&mut cells, lanes, &taken, value)?;
            open = rest;
        }
        if let Some(value) = else_expr {
            self.fill(&mut cells, lanes, &open, value)?;
        }
        Ok(cells)
    }

    fn fill(
        &self,
        cells: &mut [Cell<'a>],
        lanes: &[usize],
        positions: &[usize],
        value: &'a Expr,
    ) -> Result<(), QueryError> {
        let selected = positions
            .iter()
            .map(|position| lanes[*position])
            .collect::<Vec<_>>();
        for (position, cell) in positions.iter().zip(self.node(value, &selected)?) {
            cells[*position] = cell;
        }
        Ok(())
    }
}

fn constant<'a>(cell: Cell<'a>, lanes: &[usize]) -> Vec<Cell<'a>> {
    vec![cell; lanes.len()]
}
