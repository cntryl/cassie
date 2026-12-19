//! Ownership of the row directories used by scalar aggregation.
use std::mem::size_of;

use super::{check_timeout, group_memory, Batch, BatchRow, QueryError};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::grow_vec;
use cassie_runtime::memory::owned::try_reserve_vec;
use cassie_runtime::memory::retained::{add, mul};

#[cfg(test)]
#[path = "group_rows_tests.rs"]
mod tests;

pub(super) struct AggregateInput {
    pub(super) rows: Vec<BatchRow>,
    pub(super) directory: QueryMemoryReservation,
}

impl AggregateInput {
    pub(super) fn from_batches(
        batches: Vec<Batch>,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        let mut length = 0;
        let mut original_bytes = mul(batches.capacity(), size_of::<Batch>())?;
        for rows in &batches {
            check_timeout(controls)?;
            length = add(length, rows.len())?;
            original_bytes = add(original_bytes, mul(rows.capacity(), size_of::<BatchRow>())?)?;
        }

        let directory = controls.reserve_query_memory(original_bytes)?;
        let mut batches = batches;
        if batches.len() <= 1 {
            let rows = batches.pop().unwrap_or_default();
            drop(batches);
            let mut directory = directory;
            directory.shrink_to(mul(rows.capacity(), size_of::<BatchRow>())?);
            return Ok(Self { rows, directory });
        }

        let (rows, replacement) = try_reserve_vec(length, &directory)?;
        let mut input = Self {
            rows,
            directory: replacement,
        };
        for batch in batches {
            for row in batch {
                check_timeout(controls)?;
                input.rows.push(row);
            }
        }
        drop(directory);
        Ok(input)
    }

    #[cfg(test)]
    pub(super) fn from_rows(
        rows: Vec<BatchRow>,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        let directory =
            controls.reserve_query_memory(mul(rows.capacity(), size_of::<BatchRow>())?)?;
        Ok(Self { rows, directory })
    }
}

pub(super) struct GroupRows {
    pub(super) rows: Vec<BatchRow>,
    memory: QueryMemoryReservation,
}

impl GroupRows {
    pub(super) fn new(controls: &QueryExecutionControls) -> Result<Self, QueryError> {
        Ok(Self {
            rows: Vec::new(),
            memory: controls.reserve_query_memory(0)?,
        })
    }

    pub(super) fn push(
        &mut self,
        row: BatchRow,
        controls: &QueryExecutionControls,
    ) -> Result<(), QueryError> {
        let bytes = group_memory::serial_row_bytes(&row, controls)?;
        let candidate = (row, self.memory.try_sibling(bytes)?);
        grow_vec(&mut self.rows, 1, &mut self.memory)?;
        self.rows.push(candidate.0);
        self.memory.absorb(candidate.1);
        Ok(())
    }
}
