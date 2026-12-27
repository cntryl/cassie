//! Storage requests bound to a query's shared execution controls.

use cassie_runtime::controls::QueryExecutionControls;

use super::StorageRequestContext;

/// Creates the storage request context for a query's controls.
pub trait QueryStorageRequest {
    /// Binds storage work to these controls' interruption, memory and scan scope.
    fn storage_request(&self) -> StorageRequestContext<'_>;
}

impl QueryStorageRequest for QueryExecutionControls {
    fn storage_request(&self) -> StorageRequestContext<'_> {
        StorageRequestContext::new(None, self.interruption(), self.request_memory())
            .with_scan_control(self.query_scan_control_scope())
            .with_heap_decode_refusal(self.retains_heap_decode_refusal())
    }
}

/// Whether the armed fixture scope cancels this controlled scan entry.
#[must_use]
pub fn should_cancel_controlled_query_scan(context: &StorageRequestContext<'_>) -> bool {
    context.should_cancel_controlled_query_scan()
}
