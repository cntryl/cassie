//! The shared query controls as the sort-key builder's controls.

use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;

use super::controls::SortKeyControls;
use super::error::SortKeyError;

impl SortKeyControls for QueryExecutionControls {
    type Error = CassieError;
    type Reservation = QueryMemoryReservation;

    fn check_interruption(&self) -> Result<(), CassieError> {
        QueryExecutionControls::check_interruption(self)
    }

    fn reserve_query_memory(&self, bytes: usize) -> Result<QueryMemoryReservation, CassieError> {
        QueryExecutionControls::reserve_query_memory(self, bytes)
    }
}

impl From<SortKeyError> for CassieError {
    fn from(error: SortKeyError) -> Self {
        match error {
            SortKeyError::Execution(message) => Self::Execution(message),
            SortKeyError::ResourceLimit(message) => Self::ResourceLimit(message),
            SortKeyError::Allocation(error) => {
                cassie_runtime::memory::owned::allocation_error(&error)
            }
            SortKeyError::Accounting(error) => error.into(),
        }
    }
}
