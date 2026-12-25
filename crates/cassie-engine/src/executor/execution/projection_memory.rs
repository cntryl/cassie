//! Bounds what a projection holds beside the rows it replaces.
use std::mem::size_of;
use std::sync::Arc;

use crate::executor::batch::{BatchRow, RowAccess, SharedShape};
use crate::executor::expression_work::{row_expression_work, row_function_work, ExpressionWork};
use crate::executor::projection::ProjectionOp;
use crate::sql::SelectItem;
use crate::types::{ColumnName, DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, grown_capacity, mul, value_clone_bytes};
use cassie_runtime::CassieError;

const SLOT_BYTES: usize = size_of::<(ColumnName, Value)>();

/// Bytes to admit before `batches` are projected.
///
/// A projection drops each input row once its output row exists. The input's
/// own leases go on covering what those rows held, so this counts only what an
/// output row needs beyond its input row, and one whole row in hand.
///
/// `evaluation` are the controls that the expressions will be evaluated with. Without them an
/// extraction from JSON copies the whole document.
pub(super) fn output_bytes(
    batches: &[super::batch::Batch],
    projection: &[SelectItem],
    controls: &QueryExecutionControls,
    evaluation: Option<&QueryExecutionControls>,
) -> Result<usize, CassieError> {
    let mut bytes = state_bytes(projection)?;
    let copies_values = !moves_values(projection);
    let largest_batch = batches.iter().map(Vec::len).max().unwrap_or(0);
    bytes = add(bytes, mul(largest_batch, size_of::<BatchRow>())?)?;
    bytes = add(
        bytes,
        mul(
            grown_capacity(batches.len(), 4)?,
            size_of::<super::batch::Batch>(),
        )?,
    )?;
    let mut widest = 0;
    let mut largest = 0;
    let mut types: Option<&Arc<Vec<DataType>>> = None;
    for (position, row) in batches.iter().flatten().enumerate() {
        controls.check_interruption_at(position)?;
        let width = output_width(row, projection);
        widest = widest.max(width);
        let held = row_bytes(row)?;
        let mut output = mul(width.max(projection.len()), SLOT_BYTES)?;
        let mut operands = 0;
        // A value from an outer row is copied, whatever the projection moves.
        if copies_values || row.has_outer_scope() {
            let values = values_work(row, projection, evaluation)?;
            output = add(output, values.result)?;
            operands = values.operands;
        } else {
            output = add(output, held.values)?;
        }
        if row.type_list().is_some() && !same_types(types, row.type_list()) {
            types = row.type_list();
            bytes = add(bytes, type_bytes(row, width)?)?;
        }
        largest = largest.max(add(add(output, operands)?, held.slots)?);
        bytes = add(bytes, output.saturating_sub(add(held.values, held.slots)?))?;
        bytes = add(bytes, row.unleased_body_bytes()?)?;
    }
    if types.is_none() && projection.iter().any(is_expression) {
        bytes = add(
            bytes,
            add(
                size_of::<Vec<DataType>>() + 2 * size_of::<usize>(),
                mul(grown_capacity(widest, 4)?, size_of::<DataType>())?,
            )?,
        )?;
    }
    add(bytes, add(largest, SharedShape::bytes(widest)?)?)
}

fn same_types(left: Option<&Arc<Vec<DataType>>>, right: Option<&Arc<Vec<DataType>>>) -> bool {
    matches!((left, right), (Some(left), Some(right)) if Arc::ptr_eq(left, right))
}

struct Held {
    slots: usize,
    values: usize,
}

fn row_bytes(row: &BatchRow) -> Result<Held, CassieError> {
    Ok(Held {
        slots: mul(row.entries().len(), SLOT_BYTES)?,
        values: row
            .entries()
            .iter()
            .try_fold(0, |bytes, (_, value)| add(bytes, value_clone_bytes(value)?))?,
    })
}

/// Whether every output value is an input value that no other output reads.
fn moves_values(projection: &[SelectItem]) -> bool {
    let mut sources = std::collections::HashSet::new();
    projection.iter().all(|item| match item {
        SelectItem::Wildcard => projection.len() == 1,
        SelectItem::Column { name, .. } => {
            sources.insert(crate::sql::ColumnIdentifierPath::reference_field_key(name))
        }
        SelectItem::WindowFunction { .. } => true,
        SelectItem::Function { .. } | SelectItem::Expr { .. } => false,
    })
}

fn is_expression(item: &SelectItem) -> bool {
    matches!(item, SelectItem::Expr { .. } | SelectItem::Function { .. })
}

fn output_width(row: &BatchRow, projection: &[SelectItem]) -> usize {
    projection
        .iter()
        .map(|item| match item {
            SelectItem::Wildcard => row.entries().len(),
            _ => 1,
        })
        .fold(0, usize::saturating_add)
}

/// Heap bytes of the values one output row holds. An expression's result is
/// bounded by the values it reads here and measured once it exists.
fn values_work(
    row: &BatchRow,
    projection: &[SelectItem],
    controls: Option<&QueryExecutionControls>,
) -> Result<ExpressionWork, CassieError> {
    let mut whole = None;
    let mut row_values = || match whole {
        Some(bytes) => Ok(bytes),
        None => row_bytes(row).map(|held| *whole.insert(held.values)),
    };
    projection
        .iter()
        .try_fold(ExpressionWork::default(), |total, item| {
            let copied = |result| ExpressionWork {
                operands: 0,
                result,
            };
            let work = match item {
                SelectItem::Wildcard | SelectItem::WindowFunction { .. } => copied(row_values()?),
                SelectItem::Column { name, .. } => {
                    copied(row.get(name).map_or(Ok(0), value_clone_bytes)?)
                }
                SelectItem::Function { function, .. } => {
                    row_function_work(&function.args, row, controls)?
                }
                SelectItem::Expr { expr, .. } => row_expression_work(expr, &[], row, controls)?,
            };
            Ok(ExpressionWork {
                // One item is evaluated at a time, beside the results before it.
                operands: total.operands.max(work.operands),
                result: add(total.result, work.result)?,
            })
        })
}

fn type_bytes(row: &BatchRow, width: usize) -> Result<usize, CassieError> {
    let slots = mul(grown_capacity(width, 4)?, size_of::<DataType>())?;
    add(
        size_of::<Vec<DataType>>() + 2 * size_of::<usize>(),
        add(slots, mul(row.maximum_type_heap_bytes()?, width)?)?,
    )
}

/// The compiled operations and output names, built once for each batch.
fn state_bytes(projection: &[SelectItem]) -> Result<usize, CassieError> {
    let slots = mul(
        grown_capacity(projection.len(), 4)?,
        size_of::<ProjectionOp>(),
    )?;
    projection.iter().try_fold(mul(slots, 2)?, |bytes, item| {
        let (source, name) = match item {
            SelectItem::Wildcard => (0, 0),
            SelectItem::Column { name, alias } => {
                (name.len(), alias.as_ref().unwrap_or(name).len())
            }
            SelectItem::Function { function, alias } => {
                (0, alias.as_ref().unwrap_or(&function.name).len())
            }
            SelectItem::WindowFunction { function, alias } => {
                (0, alias.as_ref().unwrap_or(&function.name).len())
            }
            SelectItem::Expr { alias, .. } => (0, alias.as_ref().map_or(0, String::len)),
        };
        // Resolving a direct name parses it and lists its lookup candidates.
        let names = mul(ColumnName::text_bytes(name), 2)?;
        add(bytes, add(names, mul(source, 64)?)?)
    })
}
