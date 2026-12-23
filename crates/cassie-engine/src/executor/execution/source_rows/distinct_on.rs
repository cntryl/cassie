//! Direct DISTINCT ON keeps the first occurrence of each key in complete input order.
use std::mem::size_of;

use super::{Batch, BatchRow, Expr, QueryError};
use crate::executor::typed_batch::{relational::TupleKeys, relational_diagnostics, row_bridge};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};

pub(super) fn apply(
    batches: Vec<Batch>,
    expressions: &[Expr],
    controls: &QueryExecutionControls,
    scalar: impl FnOnce(Vec<Batch>) -> Result<Vec<Batch>, QueryError>,
) -> Result<Vec<Batch>, QueryError> {
    super::super::check_timeout(controls)?;
    let count = batches
        .iter()
        .try_fold(0, |count, batch| add(count, batch.len()))?;
    if count == 0 {
        relational_diagnostics::publish("distinct_on", "empty_relation");
        return Ok(Vec::new());
    }
    let rows = super::typed::flatten(batches, count, controls)?;
    let mut memory = super::typed::admit_rows(controls, &rows, &[])?;
    memory.try_grow(resolve_bytes(&rows, expressions)?)?;
    let Some(columns) = resolve_columns(&rows, expressions, controls)? else {
        return scalar(vec![rows]);
    };
    let (keys, native) = if let Some(batch) = row_bridge::from_rows(controls, &rows, &columns)? {
        let mapped = (0..columns.len()).collect::<Vec<_>>();
        (TupleKeys::new(controls, &batch, &mapped)?, true)
    } else {
        (TupleKeys::scalar_columns(controls, &rows, &columns)?, false)
    };
    let positions = keys.distinct_positions(controls)?;
    drop(keys);
    let rows = super::typed::select(rows, positions, memory, controls)?;
    let _directory = controls.reserve_query_memory(mul(rows.len(), size_of::<BatchRow>())?)?;
    let output =
        crate::executor::batch::chunk_rows(rows, crate::executor::batch::DEFAULT_BATCH_SIZE);
    super::super::check_timeout(controls)?;
    relational_diagnostics::publish(
        "distinct_on",
        if native {
            "native_primitive_keys"
        } else {
            "bounded_semantic_keys"
        },
    );
    Ok(output)
}

/// One row resolves the names at a time, and a row that shares no lookup keeps
/// the one it builds.
fn resolve_bytes(
    rows: &[BatchRow],
    expressions: &[Expr],
) -> Result<usize, cassie_runtime::CassieError> {
    let scratch = expressions.iter().try_fold(
        mul(expressions.len(), 2 * size_of::<usize>())?,
        |bytes, expr| {
            let Expr::Column(name) = expr else {
                unreachable!("direct expressions selected")
            };
            add(bytes, add(512, mul(name.len(), 32)?)?)
        },
    )?;
    rows.iter().try_fold(scratch, |bytes, row| {
        add(bytes, row.pending_lookup_bytes()?)
    })
}

fn resolve_columns(
    rows: &[BatchRow],
    expressions: &[Expr],
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<usize>>, QueryError> {
    let mut columns = Vec::with_capacity(expressions.len());
    for expr in expressions {
        let Expr::Column(name) = expr else {
            unreachable!("direct expressions selected")
        };
        let mut previous = None;
        for row in rows {
            super::super::check_timeout(controls)?;
            let Some(value) = row.get(name) else {
                return Ok(None);
            };
            let Some(index) = row
                .entries()
                .iter()
                .position(|(_, cell)| std::ptr::eq(cell, value))
            else {
                return Ok(None);
            };
            if previous.is_some_and(|previous| previous != index) {
                return Ok(None);
            }
            previous = Some(index);
        }
        columns.push(previous.expect("nonempty input selected"));
    }
    Ok(Some(columns))
}
