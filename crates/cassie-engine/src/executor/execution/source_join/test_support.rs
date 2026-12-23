//! Loaded join inputs, charged as an operator's rows would be.
use super::{BatchRow, SourceExecutionEnv};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

pub(super) fn reserve_join_rows(
    env: &SourceExecutionEnv<'_>,
    left: &[BatchRow],
    right: &[BatchRow],
) -> Result<QueryMemoryReservation, CassieError> {
    let mut bytes = std::mem::size_of_val(left) + std::mem::size_of_val(right);
    for row in left.iter().chain(right) {
        bytes += row.unleased_body_bytes()?;
    }
    env.controls.reserve_query_memory(bytes)
}
