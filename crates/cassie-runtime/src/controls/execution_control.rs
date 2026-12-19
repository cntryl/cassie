//! Query controls as the generic subsystem execution control.

use cassie_core::request::ExecutionControl;

use super::{QueryExecutionControls, QueryMemoryReservation};
use crate::CassieError;

impl ExecutionControl for QueryExecutionControls {
    type Error = CassieError;
    type Reservation = QueryMemoryReservation;

    fn check_interruption(&self) -> Result<(), Self::Error> {
        QueryExecutionControls::check_interruption(self)
    }

    fn reserve(&self, bytes: usize) -> Result<Self::Reservation, Self::Error> {
        self.reserve_query_memory(bytes)
    }
}
