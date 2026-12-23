use crate::executor::batch::BatchRow;
use crate::executor::semantic::SemanticKey;
#[cfg(test)]
use crate::types::{ColumnName, Value};
use cassie_runtime::controls::QueryExecutionControls;

use super::state::{AggregateAccumulator, PartialAggregateGroup};
use super::QueryError;

type Reservation = cassie_runtime::controls::QueryMemoryReservation;

/// Tracks the accounted bytes of in-flight aggregate groups.
///
/// Callers add only the bytes of newly buffered rows or groups, plus the
/// growth of a retained accumulator value, so accounting stays linear in input
/// rows. Growth reserves only the delta on the existing reservation: bytes
/// already held are never released and re-requested, so a worker sharing the
/// query tracker cannot claim them in between and trigger a spurious limit.
pub(super) struct GroupMemory {
    reservation: Reservation,
}

impl GroupMemory {
    pub(super) fn new(controls: &QueryExecutionControls) -> Result<Self, QueryError> {
        let reservation = controls.reserve_query_memory(0).map_err(QueryError::from)?;
        Ok(Self { reservation })
    }

    pub(super) fn add(&mut self, bytes: usize) -> Result<(), QueryError> {
        if bytes == 0 {
            return Ok(());
        }
        self.reservation.try_grow(bytes).map_err(QueryError::from)
    }

    pub(super) fn belongs_to(&self, controls: &QueryExecutionControls) -> bool {
        self.reservation.belongs_to(controls)
    }

    pub(super) fn absorb(&mut self, other: Self) {
        self.reservation.absorb(other.reservation);
    }

    pub(super) fn into_reservation(self) -> Reservation {
        self.reservation
    }

    /// Re-accounts a retained value that changed from `before` to `after`
    /// bytes. Shrinking releases at most what this reservation holds.
    pub(super) fn resize(&mut self, before: usize, after: usize) -> Result<(), QueryError> {
        if after >= before {
            return self.add(after - before);
        }
        let held = self.reservation.bytes();
        self.reservation
            .shrink_to(held.saturating_sub(before - after));
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn serial_group_bytes(
    signature: &SemanticKey,
    values: &[(ColumnName, Value)],
    controls: &QueryExecutionControls,
) -> Result<usize, QueryError> {
    Ok(signature
        .estimated_bytes_controlled(controls)?
        .saturating_add(super::group_size::json_bytes_controlled(values, controls)?))
}

pub(super) fn serial_row_bytes(
    row: &BatchRow,
    controls: &QueryExecutionControls,
) -> Result<usize, QueryError> {
    super::group_size::json_bytes_controlled(row.entries(), controls)
}

pub(super) fn partial_group_bytes(
    signature: &SemanticKey,
    group: &PartialAggregateGroup,
    controls: &QueryExecutionControls,
) -> Result<usize, QueryError> {
    Ok(signature
        .estimated_bytes_controlled(controls)?
        .saturating_add(super::group_size::json_bytes_controlled(
            &group.group_values,
            controls,
        )?)
        .saturating_add(
            group
                .accumulators
                .iter()
                .map(AggregateAccumulator::retained_bytes)
                .fold(0, usize::saturating_add),
        ))
}

pub(super) fn json_bytes<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    serde_json::to_vec(value).map_or_default(|bytes| bytes.len())
}
