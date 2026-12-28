//! A scalar aggregate list can share the result of a native integer input.
//! Slots belong to the stored batch domain, even under different FILTERs.
use super::bound::{self, Bound, Chunk};
use super::capability::{self, Capability};
use super::operations::{prepared_bytes, prepared_date_literals, truth};
use super::{check_lane_controls, owner_bytes, Cell, ChunkVisit, QueryError, TypedBatch};
use crate::sql::ast::Expr;
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};
use std::mem::size_of;

#[derive(Clone, Copy)]
enum Slot {
    Missing,
    /// One request in this chunk already needs this physical position.
    Pending,
    Null,
    Integer(i64),
}

impl Slot {
    fn from_cell(cell: Cell<'_>) -> Result<Self, QueryError> {
        match cell {
            Cell::Null | Cell::Scalar(Value::Null) => Ok(Self::Null),
            Cell::Integer(value) => Ok(Self::Integer(value)),
            Cell::Scalar(Value::Int64(value)) => Ok(Self::Integer(*value)),
            _ => Err(QueryError::General(
                "expected a native integer input".to_owned(),
            )),
        }
    }

    fn cell(self) -> Cell<'static> {
        match self {
            Self::Integer(value) => Cell::Integer(value),
            Self::Null => Cell::Null,
            Self::Missing | Self::Pending => unreachable!("only completed slots can be folded"),
        }
    }
}

pub(in crate::executor) struct IntegerMemo {
    slots: Vec<Slot>,
    complete: bool,
}

impl TypedBatch {
    /// A node contributes at most one prepared date and one column identity.
    /// This upper bound is independent of the batch's physical encodings.
    pub(in crate::executor) fn input_floor(expr: &Expr) -> Option<usize> {
        let nodes = bound::node_count(expr);
        add(
            prepared_bytes(nodes, nodes).ok()?,
            add(
                bound::bound_bytes(expr).ok()?,
                bound::vector_bytes(expr).ok()?,
            )
            .ok()?,
        )
        .ok()
    }

    /// Native integer CASE checks both result types. A simple boolean
    /// FILTER has no constant work to retain across batches.
    pub(in crate::executor) fn input_selection_bytes(
        &self,
        expr: &Expr,
        filter: Option<&Expr>,
        params: &[Value],
    ) -> Option<usize> {
        if capability::expression(expr, self.schema(), params) != Capability::NativeTyped {
            return None;
        }
        let Some(filter) = filter else {
            return Some(0);
        };
        let column = match filter {
            Expr::Column(name) => name,
            Expr::Not { expr } => match expr.as_ref() {
                Expr::Column(name) => name,
                _ => return None,
            },
            _ => return None,
        };
        if self.schema()[self.column_index(column)?].1 != DataType::Boolean {
            return None;
        }
        owner_bytes::<Vec<usize>>(mul(self.len(), size_of::<usize>()).ok()?).ok()
    }

    pub(in crate::executor) fn input_memo_bytes(&self) -> Option<usize> {
        mul(self.domain, size_of::<Slot>()).ok()
    }

    /// The caller owns the reservation for the entire list of memos.
    pub(in crate::executor) fn input_memo(&self) -> IntegerMemo {
        IntegerMemo {
            slots: vec![Slot::Missing; self.domain],
            complete: false,
        }
    }
}

/// One direct input or the THEN arm of a single searched CASE. Binding still
/// uses the ordinary tree, including dictionary tables and prepared dates.
struct Input<'a, 'b> {
    value: &'a Bound<'b>,
    guard: Option<&'a Bound<'b>>,
    otherwise: Slot,
}

impl<'a, 'b> Input<'a, 'b> {
    fn new(bound: &'a Bound<'b>, branch: bool) -> Result<Self, QueryError> {
        if branch {
            if let Bound::Case {
                branches,
                otherwise,
            } = bound
            {
                if let [(guard, value)] = branches.as_slice() {
                    let otherwise = match otherwise.as_deref() {
                        None => Slot::Null,
                        Some(Bound::Constant(cell)) => Slot::from_cell(*cell)?,
                        _ => unreachable!("shared CASE has a literal ELSE"),
                    };
                    return Ok(Self {
                        value,
                        guard: Some(guard),
                        otherwise,
                    });
                }
            }
            unreachable!("shared branch belongs to one searched CASE");
        }
        Ok(Self {
            value: bound,
            guard: None,
            otherwise: Slot::Null,
        })
    }

    fn demanded(&self, batch: &'b TypedBatch, lane: usize) -> Result<bool, QueryError> {
        match self.guard {
            Some(guard) => Ok(truth(guard.eval(batch, lane)?)? == Some(true)),
            None => Ok(true),
        }
    }
}

impl IntegerMemo {
    /// The list has checked native eligibility and admitted the optional
    /// workspace before evaluating its first spec.
    pub(in crate::executor) fn visit(
        &mut self,
        batch: &TypedBatch,
        controls: &QueryExecutionControls,
        expr: &Expr,
        params: &[Value],
        branch: bool,
        mut visit: impl FnMut(ChunkVisit<'_>) -> Result<(), QueryError>,
    ) -> Result<(), QueryError> {
        if batch.len() == 0 {
            return Ok(());
        }
        if !branch && self.complete {
            for lane in 0..batch.len() {
                visit(ChunkVisit::Lane(
                    lane,
                    self.slots[batch.position(lane)?].cell(),
                ))?;
            }
            return Ok(());
        }
        let (dates, _literal_memory) = prepared_date_literals(controls, expr, batch, true)?;
        let _bound_memory = bound::admit(controls, expr)?;
        let bound = Bound::bind(expr, batch, params, &dates);
        let input = Input::new(&bound, branch)?;
        let mut start = 0;
        let chunked = bound.is_chunked();
        if chunked {
            let _vector_memory = bound::admit_vectors(controls, expr)?;
            while start < batch.len() {
                check_lane_controls(controls, start)?;
                let Some(chunk) = Chunk::new(batch, start) else {
                    break;
                };
                let Some((values, valid)) = self.vector(&input, &chunk) else {
                    break;
                };
                visit(ChunkVisit::Chunk {
                    values: &values,
                    valid: &valid,
                })?;
                start += bound::CHUNK;
            }
        }
        for lane in start..batch.len() {
            let result = if input.demanded(batch, lane)? {
                let slot = &mut self.slots[batch.position(lane)?];
                if matches!(slot, Slot::Missing) {
                    *slot = Slot::from_cell(input.value.eval(batch, lane)?)?;
                }
                *slot
            } else {
                input.otherwise
            };
            visit(ChunkVisit::Lane(lane, result.cell()))?;
        }
        // A completed lane-only root can skip its next bind. Chunked
        // consumers keep their chunk folds, including after a decline.
        if !branch && !chunked && batch.selected_positions().is_none() {
            self.complete = true;
        }
        Ok(())
    }

    /// A declined vector has no answers. Unmark its pending positions so
    /// the lane evaluator starts at the original chunk boundary.
    fn vector(&mut self, input: &Input<'_, '_>, chunk: &Chunk) -> Option<(Vec<i64>, Vec<bool>)> {
        let len = chunk.len();
        let mask = match input.guard {
            Some(guard) => Some(guard.vector(chunk)?.into_bool(len)?),
            None => None,
        };
        let wanted = |lane: usize| {
            mask.as_ref()
                .is_none_or(|(truth, valid)| truth[lane] && valid[lane])
        };
        let mut missing = Chunk {
            positions: Vec::with_capacity(len),
        };
        for (lane, &position) in chunk.positions.iter().enumerate() {
            if wanted(lane) && matches!(self.slots[position], Slot::Missing) {
                self.slots[position] = Slot::Pending;
                missing.positions.push(position);
            }
        }
        if !missing.positions.is_empty() {
            let answers = input
                .value
                .vector(&missing)
                .and_then(|vector| vector.integers(missing.len()));
            let Some((values, valid)) = answers else {
                for position in missing.positions {
                    self.slots[position] = Slot::Missing;
                }
                return None;
            };
            for (lane, position) in missing.positions.into_iter().enumerate() {
                self.slots[position] = if valid[lane] {
                    Slot::Integer(values[lane])
                } else {
                    Slot::Null
                };
            }
        }
        let mut values = vec![0; len];
        let mut valid = vec![false; len];
        for (lane, &position) in chunk.positions.iter().enumerate() {
            let slot = if wanted(lane) {
                self.slots[position]
            } else {
                input.otherwise
            };
            if let Slot::Integer(value) = slot {
                values[lane] = value;
                valid[lane] = true;
            }
        }
        Some((values, valid))
    }
}
