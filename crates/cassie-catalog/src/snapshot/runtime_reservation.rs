//! Query-memory reservations as catalog snapshot reservations.

use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

use super::SnapshotReservation;

impl SnapshotReservation for QueryMemoryReservation {
    type Error = CassieError;

    fn try_grow(&mut self, additional_bytes: usize) -> Result<(), Self::Error> {
        QueryMemoryReservation::try_grow(self, additional_bytes)
    }
}
