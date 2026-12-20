use super::RuntimeState;
use cassie_runtime::controls::QueryExecutionControls;
impl RuntimeState {
    /// Records a storage operation engine-wide and for the statement that made it.
    pub(crate) fn record_statement_storage_access(
        &self,
        controls: &QueryExecutionControls,
        family: &str,
        write: bool,
        success: bool,
    ) {
        self.record_storage_access(family, write, success);
        controls.statement_work().record_storage(family, write);
    }
}

#[cfg(test)]
#[path = "statement_work_tests.rs"]
mod tests;
