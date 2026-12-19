//! Engine adapter for the native BIT/VARBIT sort key builder in `cassie-executor`.
use crate::app::CassieError;
use crate::executor::semantic::SemanticValue;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use crate::types::{DataType, Value};
use cassie_executor::ordering::controls::SortKeyControls;
use cassie_executor::ordering::error::SortKeyError;
use cassie_executor::ordering::sort_bit;

#[cfg(test)]
#[path = "sort_bit_tests.rs"]
mod tests;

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
                crate::runtime::owned_memory::allocation_error(&error)
            }
            SortKeyError::Accounting(error) => error.into(),
        }
    }
}

pub(in crate::executor) fn eligible(value: &Value, data_type: Option<&DataType>) -> bool {
    sort_bit::eligible(value, data_type)
}

pub(super) fn build(
    value: &Value,
    controls: &QueryExecutionControls,
) -> Result<(SemanticValue, usize), CassieError> {
    build_observing(value, controls, |_| {})
}

fn build_observing(
    value: &Value,
    controls: &QueryExecutionControls,
    observe_chunk: impl FnMut(usize),
) -> Result<(SemanticValue, usize), CassieError> {
    sort_bit::build_observing(value, controls, observe_chunk)
}
