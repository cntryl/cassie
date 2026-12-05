//! Memory retained from decoded COPY input through atomic batch publication.

use std::mem::size_of;

use crate::app::{CassieError, StagedWriteSnapshot, TransactionRowChange};
use crate::midge::adapter::DocumentWriteOp;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};

pub(super) fn reserve_staged_row(
    memory: &mut QueryMemoryReservation,
    row_id: &str,
    row_id_capacity: usize,
    payload: &serde_json::Value,
) -> Result<(), CassieError> {
    use crate::runtime::accounted::json::{retained_bytes, JSON_MAP_ENTRY_BYTES};

    // One complete BTree node per key bounds unused slots in both the write
    // map and duplicate ID directory, including their first insertion.
    let directory = 2 * JSON_MAP_ENTRY_BYTES;
    let ids = row_id_capacity
        .checked_add(row_id.len())
        .ok_or_else(overflow)?;
    let payload_bytes = retained_bytes(payload)?;
    let bytes = directory
        .checked_add(ids)
        .and_then(|bytes| bytes.checked_add(payload_bytes))
        .ok_or_else(overflow)?;
    memory.try_grow(bytes)
}

pub(super) fn publication_operations(
    staged: &StagedWriteSnapshot,
    controls: &QueryExecutionControls,
) -> Result<(Vec<DocumentWriteOp>, QueryMemoryReservation), CassieError> {
    use crate::runtime::accounted::json::{retained_bytes, JSON_MAP_ENTRY_BYTES};

    let changes = staged.ordered_changes();
    let batch_bytes = changes.iter().try_fold(0usize, |bytes, (id, change)| {
        let TransactionRowChange::Upsert(payload) = change else {
            return Err(CassieError::Execution(
                "COPY staging produced a delete".to_owned(),
            ));
        };
        let payload_bytes = retained_bytes(payload)?;
        bytes
            .checked_add(size_of::<DocumentWriteOp>())
            .and_then(|bytes| bytes.checked_add(id.len()))
            .and_then(|bytes| bytes.checked_add(payload_bytes))
            .ok_or_else(overflow)
    })?;
    // The incoming ops, canonical ops, sorted collection ops and retry-owned
    // prepared rows overlap. Admit the complete equivalent directories and
    // payloads before cloning anything.
    let bytes = batch_bytes
        .checked_mul(4)
        .and_then(|bytes| bytes.checked_add(4 * JSON_MAP_ENTRY_BYTES))
        .ok_or_else(overflow)?;
    let reservation = controls.reserve_query_memory(bytes)?;
    let (mut operations, directory) =
        crate::runtime::owned_memory::try_reserve_vec(changes.len(), &reservation)?;
    for (id, change) in changes {
        controls.check_interruption()?;
        let TransactionRowChange::Upsert(payload) = change else {
            return Err(CassieError::Execution(
                "COPY staging produced a delete".to_owned(),
            ));
        };
        operations.push(DocumentWriteOp::Put {
            id: id.clone(),
            payload: payload.clone(),
        });
    }
    let mut reservation = reservation;
    reservation.absorb(directory);
    Ok((operations, reservation))
}

fn overflow() -> CassieError {
    CassieError::ResourceLimit("COPY row memory accounting overflow".to_owned())
}

pub(super) fn phase(
    name: &'static str,
    started: std::time::Instant,
    controls: &QueryExecutionControls,
    succeeded: bool,
) {
    tracing::debug!(
        phase = name,
        elapsed_ms = started.elapsed().as_millis(),
        accounted_bytes = controls.current_query_memory_bytes(),
        peak_accounted_bytes = controls.peak_query_memory_bytes(),
        succeeded,
        "COPY phase completed"
    );
}

pub(super) struct CopyStagingPhase<'a> {
    started: std::time::Instant,
    controls: &'a QueryExecutionControls,
    completed: bool,
}

impl<'a> CopyStagingPhase<'a> {
    pub(super) fn new(controls: &'a QueryExecutionControls) -> Self {
        Self {
            started: std::time::Instant::now(),
            controls,
            completed: false,
        }
    }

    pub(super) fn completed(&mut self) {
        phase("staging", self.started, self.controls, true);
        self.completed = true;
    }
}

impl Drop for CopyStagingPhase<'_> {
    fn drop(&mut self) {
        if !self.completed {
            phase("staging", self.started, self.controls, false);
        }
    }
}
