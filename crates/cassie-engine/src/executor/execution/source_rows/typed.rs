//! Selected blocking relational keys; complete input eligibility precedes conversion.
use std::mem::size_of;

use super::{Batch, BatchRow, QueryError, SetOperator};
use crate::executor::typed_batch::{
    relational::{self, TupleKeys},
    relational_diagnostics, row_bridge,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};

pub(super) fn distinct_batches(
    batches: Vec<Batch>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    super::super::check_timeout(controls)?;
    let count = batches
        .iter()
        .try_fold(0, |count, batch| add(count, batch.len()))?;
    if count == 0 {
        relational_diagnostics::publish("distinct", "empty_relation");
        return Ok(Vec::new());
    }
    let rows = flatten(batches, count, controls)?;
    let rows = distinct(rows, controls)?;
    let _directory = controls.reserve_query_memory(mul(rows.len(), size_of::<BatchRow>())?)?;
    let output =
        crate::executor::batch::chunk_rows(rows, crate::executor::batch::DEFAULT_BATCH_SIZE);
    super::super::check_timeout(controls)?;
    Ok(output)
}

pub(super) fn distinct(
    rows: Vec<BatchRow>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    #[cfg(test)]
    relational_diagnostics::input_handoff();
    super::super::check_timeout(controls)?;
    if rows.is_empty() {
        relational_diagnostics::publish("distinct", "empty_relation");
        return Ok(Vec::new());
    }
    let memory = admit_rows(controls, &rows, &[])?;
    let (keys, native) = keys(
        controls,
        &rows,
        rows.first().map_or(0, |row| row.entries().len()),
    )?;
    let positions = keys.distinct_positions(controls)?;
    drop(keys);
    let output = select(rows, positions, memory, controls)?;
    super::super::check_timeout(controls)?;
    relational_diagnostics::publish(
        "distinct",
        if native {
            "native_primitive_keys"
        } else {
            "bounded_semantic_keys"
        },
    );
    Ok(output)
}

pub(super) fn set(
    left: Vec<BatchRow>,
    right: Vec<BatchRow>,
    left_names: &[crate::types::ColumnName],
    operator: SetOperator,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    super::super::check_timeout(controls)?;
    let total = add(left.len(), right.len())?;
    if total == 0 {
        relational_diagnostics::publish("set", "empty_relation");
        return Ok(Vec::new());
    }
    let mut memory = admit_rows(controls, &left, &right)?;
    let right = super::rekey_set_rows(left_names, right);
    let width = left
        .first()
        .or_else(|| right.first())
        .map_or(0, |row| row.entries().len());
    let (left_keys, left_native) = keys(controls, &left, width)?;
    let (right_keys, right_native) = keys(controls, &right, width)?;
    let positions = relational::set_positions(controls, &left_keys, &right_keys, operator)?;
    drop((left_keys, right_keys));
    memory.try_grow(mul(positions.get().len(), size_of::<BatchRow>())?)?;
    let mut left = left.into_iter().map(Some).collect::<Vec<_>>();
    let mut right = right.into_iter().map(Some).collect::<Vec<_>>();
    let mut output = Vec::with_capacity(positions.get().len());
    for &(is_right, position) in positions.get() {
        super::super::check_timeout(controls)?;
        let input = if is_right { &mut right } else { &mut left };
        output.extend(input[position].take());
    }
    drop((left, right, positions));
    let output = settled(controls, output, memory)?;
    super::super::check_timeout(controls)?;
    relational_diagnostics::publish(
        "set",
        if left_native && right_native {
            "native_primitive_keys"
        } else {
            "bounded_semantic_keys"
        },
    );
    Ok(output)
}

fn keys(
    controls: &QueryExecutionControls,
    rows: &[BatchRow],
    width: usize,
) -> Result<(TupleKeys, bool), QueryError> {
    let _columns_memory = controls.reserve_query_memory(mul(width, size_of::<usize>())?)?;
    let columns = (0..width).collect::<Vec<_>>();
    if rows.iter().all(|row| row.entries().len() == width) {
        if let Some(batch) = row_bridge::from_rows(controls, rows, &columns)? {
            return TupleKeys::new(controls, &batch, &columns).map(|keys| (keys, true));
        }
    }
    TupleKeys::scalar_rows(controls, rows).map(|keys| (keys, false))
}

/// Moves `count` rows into one directory.
pub(super) fn flatten(
    batches: Vec<Batch>,
    count: usize,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    // The rows' own leases cover the directories this one replaces.
    let _directory = controls.reserve_query_memory(mul(count, size_of::<BatchRow>())?)?;
    let mut rows = Vec::with_capacity(count);
    for row in batches.into_iter().flatten() {
        super::super::check_timeout(controls)?;
        rows.push(row);
    }
    Ok(rows)
}

/// Keeps the rows at `positions`, in that order, and releases the others.
pub(super) fn select(
    rows: Vec<BatchRow>,
    positions: Vec<usize>,
    mut memory: QueryMemoryReservation,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    memory.try_grow(mul(positions.len(), size_of::<BatchRow>())?)?;
    let mut input = rows.into_iter().map(Some).collect::<Vec<_>>();
    let mut output = Vec::with_capacity(positions.len());
    for position in positions {
        super::super::check_timeout(controls)?;
        output.extend(input[position].take());
    }
    drop(input);
    settled(controls, output, memory)
}

/// Charges the rows that are left for themselves and releases the others.
fn settled(
    controls: &QueryExecutionControls,
    rows: Vec<BatchRow>,
    memory: QueryMemoryReservation,
) -> Result<Vec<BatchRow>, QueryError> {
    let mut output = vec![rows];
    crate::executor::batch::settle(controls, &mut output, Some(memory))?;
    Ok(output.pop().unwrap_or_default())
}

/// Admits rows that arrived without an owner.
pub(super) fn admit_rows(
    controls: &QueryExecutionControls,
    left: &[BatchRow],
    right: &[BatchRow],
) -> Result<QueryMemoryReservation, QueryError> {
    super::super::check_timeout(controls)?;
    let bytes = left
        .iter()
        .chain(right)
        .try_fold(0, |bytes, row| add(bytes, row.unleased_body_bytes()?))?;
    controls
        .reserve_query_memory(bytes)
        .map_err(QueryError::from)
}
