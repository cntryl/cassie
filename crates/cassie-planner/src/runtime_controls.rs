//! The shared query controls as the CTE dependency walk's controls.

use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;

use crate::Controls;

impl Controls for QueryExecutionControls {
    type Error = CassieError;
    type Reservation = QueryMemoryReservation;

    fn check_interruption(&self) -> Result<(), Self::Error> {
        Self::check_interruption(self)
    }
    fn reserve_query_memory(&self, bytes: usize) -> Result<Self::Reservation, Self::Error> {
        Self::reserve_query_memory(self, bytes)
    }
    fn depth_error() -> Self::Error {
        CassieError::ResourceLimit("CTE dependency nesting exceeds 128 levels".into())
    }
}
