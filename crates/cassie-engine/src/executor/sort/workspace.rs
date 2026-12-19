//! Fitting sort run admission before any key or spill record is created.

use crate::app::StatementReadControls;
use std::cell::Cell;
use std::sync::Arc;

use cassie_core::request::RequestMemoryRefusal;

use crate::app::StatementDataRead;
use crate::executor::QueryError;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;

thread_local! {
    static OWNER: Cell<Option<*const StatementDataRead>> = const { Cell::new(None) };
}

struct Restore(Option<*const StatementDataRead>);

impl Drop for Restore {
    fn drop(&mut self) {
        OWNER.set(self.0);
    }
}

pub(crate) fn classify<T>(controls: &QueryExecutionControls, execute: impl FnOnce() -> T) -> T {
    let _restore = Restore(OWNER.replace(controls.statement_read().map(Arc::as_ptr)));
    execute()
}

pub(super) fn reserve(
    controls: &QueryExecutionControls,
    bytes: usize,
) -> Result<QueryMemoryReservation, QueryError> {
    let owner = OWNER.get();
    #[cfg(any(test, feature = "transport-test-hooks"))]
    let _pressure = crate::app::transport::portal::test_hooks::workspace_pressure(controls, bytes);
    if owner.is_none() || owner != controls.statement_read().map(Arc::as_ptr) {
        return controls
            .reserve_query_memory(bytes)
            .map_err(QueryError::from);
    }
    controls
        .request_memory()
        .reserve_classified(bytes)
        .map(QueryMemoryReservation::from_core)
        .map_err(|refusal| match refusal {
            RequestMemoryRefusal::LocalLimit(error) => QueryError::SortRunWorkspaceRefused(error),
            other => QueryError::from(cassie_runtime::controls::memory_budget_error(
                other.into_budget_error(),
            )),
        })
}
