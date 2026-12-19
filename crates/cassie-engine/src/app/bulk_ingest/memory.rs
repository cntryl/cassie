//! Memory retained from decoded COPY input through atomic batch publication.

use crate::app::{StagedWriteSnapshot, TransactionRowChange};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use cassie_storage::adapter::DocumentWriteRef;

pub(super) fn reserve_duplicate_id(
    memory: &mut QueryMemoryReservation,
    row_id: &str,
) -> Result<(), CassieError> {
    let bytes = cassie_runtime::accounted::json::JSON_MAP_ENTRY_BYTES
        .checked_add(row_id.len())
        .ok_or_else(overflow)?;
    memory.try_grow(bytes)
}

pub(super) fn publication_operations<'a>(
    staged: &'a StagedWriteSnapshot,
    controls: &QueryExecutionControls,
) -> Result<(Vec<DocumentWriteRef<'a>>, QueryMemoryReservation), CassieError> {
    let changes = staged.ordered_changes();
    if changes
        .values()
        .any(|change| matches!(change, TransactionRowChange::Delete))
    {
        return Err(CassieError::Execution(
            "COPY staging produced a delete".to_owned(),
        ));
    }
    let mut reservation = controls.reserve_query_memory(0)?;
    let operations =
        crate::app::statement_mutation::borrow_operations(changes, controls, &mut reservation)?;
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
