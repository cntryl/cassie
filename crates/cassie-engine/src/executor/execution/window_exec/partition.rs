//! Scalar window membership and keys own their allocations for as long as they are used.
use crate::executor::filter::EvaluationMemory;
use crate::types::semantic_index::{Entry, KeyedMap};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::grow_vec;

use super::{
    check_timeout, evaluate_owned_window_expr, AdmittedWindowBuffer, BatchRow, QueryError,
    SemanticKey, WindowExecutionContext, WindowFunctionCall,
};

pub(super) type WindowPartitions = KeyedMap<SemanticKey, WindowPartition>;

pub(super) struct WindowPartition {
    pub(super) indices: Vec<usize>,
    slots: QueryMemoryReservation,
    _key_memory: QueryMemoryReservation,
}

pub(super) fn build(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    context: &WindowExecutionContext<'_>,
) -> Result<WindowPartitions, QueryError> {
    let mut partitions = WindowPartitions::new(Some(context.controls))?;
    for (index, row) in rows.iter().enumerate() {
        check_timeout(context.controls)?;
        let (key_memory, key) = partition_key(row, function, context)?;
        let partition = match partitions.entry(key)? {
            Entry::Occupied(entry) => {
                drop(key_memory);
                entry.into_mut()
            }
            Entry::Vacant(entry) => entry.insert(WindowPartition {
                indices: Vec::new(),
                slots: context.controls.reserve_query_memory(0)?,
                _key_memory: key_memory,
            }),
        };
        grow_vec(&mut partition.indices, 1, &mut partition.slots)?;
        partition.indices.push(index);
    }
    check_timeout(context.controls)?;
    Ok(partitions)
}

fn partition_key(
    row: &BatchRow,
    function: &WindowFunctionCall,
    context: &WindowExecutionContext<'_>,
) -> Result<(QueryMemoryReservation, SemanticKey), QueryError> {
    let mut parts = AdmittedWindowBuffer::new(function.partition_by.len(), context.controls)?;
    for expr in &function.partition_by {
        let memory = EvaluationMemory::new(context.controls)?;
        let value = evaluate_owned_window_expr(row, expr, &memory, context)?;
        check_timeout(context.controls)?;
        let (part, retained) = crate::executor::sort::key_part::convert_group_key(
            row,
            expr,
            &value,
            context.user_functions,
            context.controls,
        )?;
        drop(value);
        drop(memory);
        parts.memory.absorb(retained);
        parts.values.push(part);
    }
    Ok((
        parts.memory,
        SemanticKey::from_semantic_values(parts.values),
    ))
}
