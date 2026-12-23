//! Ownership of the row directories used by scalar aggregation.
use super::{check_timeout, Batch, BatchRow, QueryError};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::grow_vec;
use cassie_runtime::memory::owned::try_reserve_vec;
use cassie_runtime::memory::retained::add;
#[cfg(test)]
use cassie_runtime::memory::retained::mul;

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
        for rows in &batches {
            check_timeout(controls)?;
            length = add(length, rows.len())?;
        }

        // The rows' own leases cover the directories they arrive in.
        let directory = controls.reserve_query_memory(0)?;
        let mut batches = batches;
        if batches.len() <= 1 {
            let rows = batches.pop().unwrap_or_default();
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
        let directory = controls
            .reserve_query_memory(mul(rows.capacity(), std::mem::size_of::<BatchRow>())?)?;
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

    /// Every row of the input as one group.
    pub(super) fn whole(input: AggregateInput) -> Self {
        let AggregateInput { rows, directory } = input;
        Self {
            rows,
            memory: directory,
        }
    }

    pub(super) fn push(
        &mut self,
        row: BatchRow,
        controls: &QueryExecutionControls,
    ) -> Result<(), QueryError> {
        check_timeout(controls)?;
        // The body of a row with its own lease is already charged.
        let bytes = row.unleased_body_bytes()?;
        let candidate = (row, self.memory.try_sibling(bytes)?);
        grow_vec(&mut self.rows, 1, &mut self.memory)?;
        self.rows.push(candidate.0);
        self.memory.absorb(candidate.1);
        Ok(())
    }
}
