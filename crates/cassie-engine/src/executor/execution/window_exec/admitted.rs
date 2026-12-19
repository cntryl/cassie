//! A window directory and the reservation covering its backing allocation.
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;

use super::QueryError;

pub(super) struct AdmittedWindowBuffer<T> {
    pub(super) values: Vec<T>,
    pub(super) memory: QueryMemoryReservation,
}

impl<T> AdmittedWindowBuffer<T> {
    pub(super) fn new(count: usize, controls: &QueryExecutionControls) -> Result<Self, QueryError> {
        let bytes = cassie_runtime::memory::retained::mul(count, std::mem::size_of::<T>())?;
        let memory = controls.reserve_query_memory(bytes)?;
        let mut output = Self {
            values: Vec::new(),
            memory,
        };
        output
            .values
            .try_reserve_exact(count)
            .map_err(|error| cassie_runtime::memory::owned::allocation_error(&error))?;
        if output.values.capacity() > count {
            return Err(cassie_runtime::CassieError::ResourceLimit(
                "window directory exceeded its admission".into(),
            )
            .into());
        }
        Ok(output)
    }
}
